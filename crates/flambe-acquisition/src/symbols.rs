//! Symbolication: addresses to function names, for the target and its dylibs.
//!
//! Two directions, both needed:
//!
//! * **address → name**, to turn an unwound stack frame into something a call
//!   tree can show;
//! * **name → address**, so that `instrument("B")` can resolve host-side and the
//!   backend can attach to an address rather than re-implementing symbol lookup
//!   in every agent.
//!
//! M0 found the load-bearing constraint here: an ordinary Rust function is a
//! *local* symbol, not an export, so anything that only walks the export table
//! silently fails on real Rust code. This reads the full Mach-O symbol table.
//!
//! What it cannot do is read symbols that are not on disk. macOS keeps system
//! dylibs in the dyld shared cache with no backing file, so a frame in
//! `libsystem_kernel.dylib` resolves to the module and an offset but no name.
//! That is reported honestly as [`ResolvedFrame::name`] being `None`; a backend
//! with a live session can fill those in — see
//! [`crate::backend::Backend::symbolicate_remote`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use flambe_flat as flat;

/// One module loaded in the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    /// Short name, e.g. `libsystem_c.dylib`.
    pub name: Arc<str>,
    /// Path on disk, if it has one. System dylibs in the shared cache do not.
    pub path: Option<Arc<Path>>,
    /// Runtime base address in the target.
    pub base: u64,
    pub size: u64,
}

impl Module {
    pub fn contains(&self, address: u64) -> bool {
        address >= self.base && address < self.base.saturating_add(self.size)
    }
}

/// The address space of the target, as a sorted list of modules.
#[derive(Debug, Default, Clone)]
pub struct ModuleMap {
    modules: rpds::VectorSync<Module>,
}

impl ModuleMap {
    pub fn new(modules: impl IntoIterator<Item = Module>) -> Self {
        let mut modules: Vec<Module> = modules.into_iter().collect();
        modules.sort_by_key(|m| m.base);
        ModuleMap {
            modules: modules.into_iter().collect(),
        }
    }

    /// The module containing `address`, by binary search.
    pub fn find(&self, address: u64) -> Option<&Module> {
        // `partition_point` by hand: a persistent vector has no such method, and
        // this is called once per sampled frame, so it stays a binary search
        // rather than becoming the linear scan a `take_while` would be.
        // Indexing an `rpds::Vector` is O(log32 n).
        let mut lo = 0;
        let mut hi = self.modules.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.modules[mid].base <= address {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (0..lo)
            .rev()
            .map(|i| &self.modules[i])
            .find(|m| m.contains(address))
    }

    pub fn iter(&self) -> impl Iterator<Item = &Module> {
        self.modules.iter()
    }

    pub fn len(&self) -> usize {
        self.modules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Whether `address` lands in *any* loaded module.
    ///
    /// The unwinder uses this to reject a candidate return address: a frame
    /// pointer chain that has gone wrong usually produces a plausible-looking
    /// value that belongs to no module at all.
    pub fn is_mapped(&self, address: u64) -> bool {
        self.find(address).is_some()
    }
}

/// One module's symbol table, read from disk and sorted for lookup.
#[derive(Debug)]
struct ModuleSymbols {
    /// `(file address, index into names)`, sorted by address.
    addresses: Box<[(u64, u32)]>,
    names: Box<[String]>,
    /// `(index into names, file address)`, sorted by name, one per name: the
    /// first symbol of that name in the table.
    by_name: Box<[(u32, u64)]>,
    /// The module's preferred base in the file — for Mach-O, `__TEXT`'s vmaddr.
    /// The runtime slide is `module.base - preferred_base`.
    preferred_base: u64,
}

impl ModuleSymbols {
    fn load(path: &Path) -> Result<ModuleSymbols, SymbolError> {
        with_object(path, |binary| {
            let mut names = Vec::new();
            let mut addresses = Vec::new();
            for (address, raw) in text_symbols(binary) {
                let index = names.len() as u32;
                addresses.push((address, index));
                names.push(raw.to_string());
            }
            let by_name = by_name(&names, &addresses);
            addresses.sort_by_key(|(a, _)| *a);

            ModuleSymbols {
                addresses: addresses.into_boxed_slice(),
                names: names.into_boxed_slice(),
                by_name,
                preferred_base: preferred_base(binary),
            }
        })
    }

    /// The symbol covering `file_address`, and how far into it we are.
    fn lookup(&self, file_address: u64) -> Option<(&str, u64)> {
        let i = self.addresses.partition_point(|(a, _)| *a <= file_address);
        if i == 0 {
            return None;
        }
        let (start, name_index) = self.addresses[i - 1];
        Some((
            self.names[name_index as usize].as_str(),
            file_address - start,
        ))
    }

    /// The file address of the first symbol named exactly `name`.
    fn address_of(&self, name: &str) -> Option<u64> {
        let found = self
            .by_name
            .binary_search_by(|&(index, _)| self.names[index as usize].as_str().cmp(name));
        found.ok().map(|at| self.by_name[at].1)
    }
}

/// The symbols as `(index into names, file address)`, sorted by name with one
/// entry per name, the first in table order.
///
/// `addresses` is in table order, so `addresses[i]` is `names[i]`'s symbol.
fn by_name(names: &[String], addresses: &[(u64, u32)]) -> Box<[(u32, u64)]> {
    let mut by_name: Vec<(u32, u64)> = addresses.iter().map(|&(a, i)| (i, a)).collect();
    let name = |&(index, _): &(u32, u64)| names[index as usize].as_str();
    // NOTE: a stable sort keeps a name's symbols in table order, so the dedup
    // keeps the first, as the symbol a name finds always has been.
    by_name.sort_by(|a, b| name(a).cmp(name(b)));
    by_name.dedup_by(|a, b| name(a) == name(b));
    by_name.into_boxed_slice()
}

/// Map the file at `path`, parse the slice for this architecture, and hand it
/// to `read`. The mapping lives only for the call.
fn with_object<T>(
    path: &Path,
    read: impl FnOnce(&object::File<'_>) -> T,
) -> Result<T, SymbolError> {
    let file = std::fs::File::open(path).map_err(|e| SymbolError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    // SAFETY: the mapping is read-only and lives only for this call. A
    // binary being rewritten underneath us would be a torn read, which the
    // parse below rejects rather than trusting.
    let data = unsafe { memmap2::Mmap::map(&file) }.map_err(|e| SymbolError::Io {
        path: path.to_path_buf(),
        source: e,
    })?;
    let slice = select_arch_slice(&data)?;
    let binary = object::File::parse(slice).map_err(|e| SymbolError::Parse {
        path: path.to_path_buf(),
        message: e.to_string(),
    })?;
    Ok(read(&binary))
}

/// The module's preferred base: `__TEXT`'s vmaddr. That is where the Mach-O
/// header sits, and the runtime slide is exactly `runtime base - __TEXT vmaddr`.
///
/// Read from the segment rather than from `Object::relative_address_base`,
/// which returns a hard-coded 0 for Mach-O. Taking that at face value made
/// every host-resolved address wrong by 0x1_0000_0000 for a PIE executable —
/// and, because the agent's own symbol lookup silently covered for it, the
/// integration test still passed. Hence the test below, which pins the value
/// against a real binary.
fn preferred_base(binary: &object::File<'_>) -> u64 {
    use object::{Object, ObjectSegment};

    binary
        .segments()
        .find(|segment| matches!(segment.name(), Ok(Some("__TEXT"))))
        .map(|segment| segment.address())
        .unwrap_or_else(|| binary.relative_address_base())
}

/// Every named code symbol defined in `binary`, as `(file address, raw name)`, in
/// symbol-table order. The names borrow from the mapped file.
fn text_symbols<'d>(binary: &object::File<'d>) -> impl Iterator<Item = (u64, &'d str)> {
    use object::{Object, ObjectSymbol};

    binary.symbols().filter_map(|symbol| {
        // Undefined symbols have no address here; absolute ones are not code.
        if symbol.address() == 0 || !symbol.is_definition() {
            return None;
        }
        let section = binary.section_by_index(symbol.section_index()?).ok()?;
        if !holds_code(&section) {
            return None;
        }
        let raw = symbol.name().ok()?;
        (!raw.is_empty()).then_some((symbol.address(), raw))
    })
}

/// Whether `section` holds machine code, by the flags the linker sets on it.
///
/// NOTE: not by `object`'s `SectionKind`, which names only the sections it
/// knows and calls the rest unknown. Data sections it does not know, such as
/// `__DATA_CONST,__const`, came through as code: issue #34.
fn holds_code(section: &object::Section<'_, '_>) -> bool {
    use object::{
        ObjectSection,
        macho::{S_ATTR_PURE_INSTRUCTIONS, S_ATTR_SOME_INSTRUCTIONS},
    };

    match section.flags() {
        object::SectionFlags::MachO { flags } => {
            flags & (S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS) != 0
        }
        _ => section.kind() == object::SectionKind::Text,
    }
}

/// Pick the arm64 slice out of a universal ("fat") binary, or return the whole
/// thing when it is a plain Mach-O.
fn select_arch_slice(data: &[u8]) -> Result<&[u8], SymbolError> {
    use object::read::macho::{MachOFatFile32, MachOFatFile64};

    if let Ok(fat) = MachOFatFile64::parse(data) {
        return pick_arch(data, fat.arches());
    }
    if let Ok(fat) = MachOFatFile32::parse(data) {
        return pick_arch(data, fat.arches());
    }
    Ok(data)
}

fn pick_arch<'d, A: object::read::macho::FatArch>(
    data: &'d [u8],
    arches: &[A],
) -> Result<&'d [u8], SymbolError> {
    let wanted = if cfg!(target_arch = "aarch64") {
        object::Architecture::Aarch64
    } else {
        object::Architecture::X86_64
    };
    let arch = arches
        .iter()
        .find(|a| a.architecture() == wanted)
        .or_else(|| arches.first())
        .ok_or(SymbolError::NoMatchingArchitecture)?;
    arch.data(data).map_err(|e| SymbolError::Parse {
        path: PathBuf::new(),
        message: e.to_string(),
    })
}

/// A resolved stack frame or function address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFrame {
    /// Module short name, or `"???"` when the address is in no known module.
    pub module: Arc<str>,
    /// Demangled function name, if we found one.
    pub name: Option<Arc<str>>,
    /// The mangled symbol, when it differed from `name`.
    pub raw_name: Option<Arc<str>>,
    /// Offset from the module's runtime base — ASLR-independent, so it is the
    /// form a saved capture should carry.
    pub module_offset: u64,
    /// Offset into the function, when a symbol was found.
    pub offset_into_symbol: Option<u64>,
    /// Runtime start address of the function, when a symbol was found.
    pub function_start: Option<u64>,
}

impl ResolvedFrame {
    /// Something printable whatever we managed to resolve.
    pub fn display_name(&self) -> Arc<str> {
        match &self.name {
            Some(name) => Arc::clone(name),
            None => Arc::from(format!("{}+{:#x}", self.module, self.module_offset)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SymbolError {
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing {path}: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("no slice for this architecture in the universal binary")]
    NoMatchingArchitecture,
    #[error("{module} has no file on disk (dyld shared cache)")]
    NoFile { module: String },
}

/// Symbolication over a target's whole address space.
///
/// Modules' symbol tables are read lazily and once: a capture typically touches
/// a handful of the forty-odd modules a trivial process loads.
#[derive(Debug)]
pub struct SymbolIndex {
    modules: ModuleMap,
    /// Keyed by module base. `None` means "we tried and could not".
    tables: flat::FlatMap<u64, Option<ModuleSymbols>>,
    failures: Vec<(Arc<str>, String)>,
}

impl SymbolIndex {
    pub fn new(modules: ModuleMap) -> Self {
        SymbolIndex {
            modules,
            tables: Default::default(),
            failures: Vec::new(),
        }
    }

    pub fn modules(&self) -> &ModuleMap {
        &self.modules
    }

    /// Modules whose symbols could not be read, with the reason. Worth showing
    /// once per session: it is the difference between "this frame has no name"
    /// and "this whole dylib has no names".
    pub fn failures(&self) -> &[(Arc<str>, String)] {
        &self.failures
    }

    /// Replace the module map, e.g. after the target dlopen'd something.
    /// Symbol tables already read for modules still present are kept.
    pub fn update_modules(&mut self, modules: ModuleMap) {
        self.tables
            .retain(|base, _| modules.iter().any(|m| m.base == *base));
        self.modules = modules;
    }

    fn table_for(&mut self, module_base: u64) -> Option<&ModuleSymbols> {
        if !self.tables.contains_key(&module_base) {
            let module = self.modules.iter().find(|m| m.base == module_base)?.clone();
            let loaded = match &module.path {
                Some(path) => match ModuleSymbols::load(path) {
                    Ok(t) => Some(t),
                    Err(e) => {
                        self.failures
                            .push((Arc::clone(&module.name), e.to_string()));
                        None
                    }
                },
                None => {
                    self.failures.push((
                        Arc::clone(&module.name),
                        "no file on disk (dyld shared cache)".to_string(),
                    ));
                    None
                }
            };
            self.tables.insert(module_base, loaded);
        }
        self.tables.get(&module_base).and_then(|t| t.as_ref())
    }

    /// Resolve one runtime address.
    ///
    /// Returns `None` only when the address is in no loaded module at all — an
    /// address that *is* mapped but has no symbol comes back with
    /// [`ResolvedFrame::name`] as `None`, which is a different and much more
    /// useful answer.
    pub fn resolve(&mut self, address: u64) -> Option<ResolvedFrame> {
        let module = self.modules.find(address)?.clone();
        let module_offset = address - module.base;
        let Some(table) = self.table_for(module.base) else {
            return Some(ResolvedFrame {
                module: module.name,
                name: None,
                raw_name: None,
                module_offset,
                offset_into_symbol: None,
                function_start: None,
            });
        };

        let slide = module.base.wrapping_sub(table.preferred_base);
        let file_address = address.wrapping_sub(slide);
        match table.lookup(file_address) {
            Some((raw, offset)) => {
                let demangled = demangle(raw);
                Some(ResolvedFrame {
                    module: module.name,
                    raw_name: demangled.as_ref().map(|_| Arc::from(raw)),
                    name: Some(
                        demangled
                            .map(Arc::from)
                            .unwrap_or_else(|| Arc::from(strip_underscore(raw))),
                    ),
                    module_offset,
                    offset_into_symbol: Some(offset),
                    function_start: Some(address - offset),
                })
            }
            None => Some(ResolvedFrame {
                module: module.name,
                name: None,
                raw_name: None,
                module_offset,
                offset_into_symbol: None,
                function_start: None,
            }),
        }
    }

    /// Find a function by name and return its runtime address.
    ///
    /// Tries the name as given and with the Mach-O leading underscore, in the
    /// main module first — `instrument("B")` should find the user's `B` and not
    /// a `B` in some dylib. Mangled names are accepted as written, which is what
    /// M0's Rust target needed: the v0 name embeds a crate-disambiguator hash,
    /// so it can only be discovered, never constructed.
    pub fn find_function(&mut self, name: &str) -> Option<u64> {
        let bases: Vec<u64> = self.modules.iter().map(|m| m.base).collect();
        for base in bases {
            if let Some(address) = self.find_function_in(base, name) {
                return Some(address);
            }
        }
        None
    }

    /// As [`SymbolIndex::find_function`], but restricted to one module.
    pub fn find_function_in(&mut self, module_base: u64, name: &str) -> Option<u64> {
        let table = self.table_for(module_base)?;
        let underscored = format!("_{name}");
        let file_address = table
            .address_of(name)
            .or_else(|| table.address_of(&underscored))?;
        let slide = module_base.wrapping_sub(table.preferred_base);
        Some(file_address.wrapping_add(slide))
    }

    /// Every function symbol in a module, as `(demangled or raw, runtime address)`.
    /// Intended for a future "pick a function to instrument" list.
    pub fn functions_in(&mut self, module_base: u64) -> Vec<(String, u64)> {
        let Some(table) = self.table_for(module_base) else {
            return Vec::new();
        };
        let slide = module_base.wrapping_sub(table.preferred_base);
        table
            .addresses
            .iter()
            .map(|(file_address, index)| {
                let raw = &table.names[*index as usize];
                let name = demangle(raw).unwrap_or_else(|| strip_underscore(raw).to_string());
                (name, file_address.wrapping_add(slide))
            })
            .collect()
    }
}

/// One function in a module: a row of the symbol browser.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FunctionEntry {
    /// Demangled, without the Mach-O underscore.
    pub name: Arc<str>,
    /// Runtime address in the target, which is what instrumenting takes.
    pub address: u64,
}

/// Every function in one module, sorted by name: what the symbol browser
/// lists.
///
/// A stored value that compares by identity, not contents. A Rust binary has
/// tens of thousands of functions, and the model is compared on every change,
/// so `==` is a pointer comparison: two lists are equal when they are the same
/// read. It serialises as a summary, never the names, so a remote client's
/// view of the model stays small.
///
/// ```
/// use flambe_acquisition::{FunctionEntry, FunctionList};
///
/// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
/// let list = FunctionList::new(
///     "demo".into(),
///     vec![entry("update", 0x20), entry("render", 0x10), entry("alias", 0x10)],
/// );
/// // Sorted by name, and one row per address: an alias is not a second
/// // function, so the first name given for an address wins.
/// let names: Vec<&str> = list.entries().iter().map(|e| &*e.name).collect();
/// assert_eq!(names, ["render", "update"]);
///
/// assert_eq!(list, list.clone(), "a clone is the same read");
/// assert_ne!(list, FunctionList::new("demo".into(), vec![]));
/// assert_eq!(
///     serde_json::to_value(&list)?,
///     serde_json::json!({ "module": "demo", "base": 0, "count": 2 })
/// );
/// # Ok::<_, serde_json::Error>(())
/// ```
#[derive(Clone)]
pub struct FunctionList {
    module: Arc<str>,
    /// Where the module was when its addresses were read: what to take from
    /// an entry's address for its offset into the module.
    base: u64,
    entries: Arc<[FunctionEntry]>,
    /// Indices into `entries`, sorted by address: what [`position`] searches.
    ///
    /// [`position`]: FunctionList::position
    by_address: Arc<[u32]>,
}

impl FunctionList {
    /// Deduplicate by address, keeping the first name in `entries` order, then
    /// sort by name.
    ///
    /// ```
    /// use flambe_acquisition::{FunctionEntry, FunctionList};
    ///
    /// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
    /// let list = FunctionList::new(
    ///     "demo".into(),
    ///     vec![entry("zeta", 0x20), entry("beta", 0x10), entry("alias", 0x20)],
    /// );
    /// let names: Vec<&str> = list.entries().iter().map(|e| &*e.name).collect();
    /// assert_eq!(names, ["beta", "zeta"], "`alias` came after `zeta` at 0x20");
    /// ```
    pub fn new(module: Arc<str>, mut entries: Vec<FunctionEntry>) -> FunctionList {
        // NOTE: a stable sort keeps an address's names in `entries` order, so
        // the dedup keeps the first.
        entries.sort_by_key(|e| e.address);
        entries.dedup_by_key(|e| e.address);
        entries.sort_by(|a, b| a.name.cmp(&b.name).then(a.address.cmp(&b.address)));
        let mut by_address: Vec<u32> = (0..entries.len() as u32).collect();
        by_address.sort_unstable_by_key(|&i| entries[i as usize].address);
        FunctionList {
            module,
            base: 0,
            entries: entries.into(),
            by_address: by_address.into(),
        }
    }

    /// The same list, its addresses read with the module at `base`.
    ///
    /// An entry's offset into its module is its address less the base, the
    /// same in every run of the program wherever the module was loaded.
    ///
    /// ```
    /// use flambe_acquisition::{FunctionEntry, FunctionList};
    ///
    /// let entry = FunctionEntry { name: "f".into(), address: 0x1_0000_3f5c };
    /// let list = FunctionList::new("demo".into(), vec![entry]).with_base(0x1_0000_0000);
    /// assert_eq!(list.base(), 0x1_0000_0000);
    /// assert_eq!(list.entries()[0].address - list.base(), 0x3f5c);
    /// ```
    pub fn with_base(mut self, base: u64) -> FunctionList {
        self.base = base;
        self
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    /// Where the function at `address` is in [`entries`](FunctionList::entries),
    /// by binary search: a list can be hundreds of thousands long, and this is
    /// asked on every keypress in the symbol browser.
    ///
    /// ```
    /// use flambe_acquisition::{FunctionEntry, FunctionList};
    ///
    /// let entry = |name: &str, address| FunctionEntry { name: name.into(), address };
    /// let list = FunctionList::new("demo".into(), vec![entry("b", 0x10), entry("a", 0x20)]);
    /// assert_eq!(list.position(0x20), Some(0), "`a` sorts first");
    /// assert_eq!(list.position(0x10), Some(1));
    /// assert_eq!(list.position(0x18), None, "only a function's own address");
    /// ```
    pub fn position(&self, address: u64) -> Option<usize> {
        let at = |i: &u32| self.entries[*i as usize].address;
        let found = self.by_address.binary_search_by_key(&address, at).ok()?;
        Some(self.by_address[found] as usize)
    }

    pub fn module(&self) -> &Arc<str> {
        &self.module
    }

    pub fn entries(&self) -> &[FunctionEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl std::fmt::Debug for FunctionList {
    /// A summary, as it serialises: a model in a failed assertion or a log
    /// line should not print every function in the target.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FunctionList")
            .field("module", &self.module)
            .field("count", &self.entries.len())
            .finish()
    }
}

impl PartialEq for FunctionList {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries) && self.base == other.base
    }
}

impl Eq for FunctionList {}

impl serde::Serialize for FunctionList {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        let mut summary = serializer.serialize_struct("FunctionList", 3)?;
        summary.serialize_field("module", &self.module)?;
        summary.serialize_field("base", &self.base)?;
        summary.serialize_field("count", &self.entries.len())?;
        summary.end()
    }
}

/// Read every function symbol in `module` from its file on disk, at its
/// runtime addresses.
///
/// Reads the whole symbol table, local symbols included, the way `nm` does,
/// and demangles every name, on every core. For a large C++ binary that is
/// hundreds of thousands of names and still takes a moment: call it off any
/// thread that has to stay responsive. A module with no file (the dyld shared
/// cache) is an error, and a stripped binary is an empty list rather than an
/// error.
pub fn read_functions(module: &Module) -> Result<FunctionList, SymbolError> {
    let path = module.path.as_ref().ok_or_else(|| SymbolError::NoFile {
        module: module.name.to_string(),
    })?;
    let entries = with_object(path, |binary| {
        let slide = module.base.wrapping_sub(preferred_base(binary));
        let mut symbols: Vec<(u64, &str)> = text_symbols(binary)
            // `ltmp` symbols are the assembler's section-start labels, not
            // functions.
            .filter(|(_, raw)| !strip_underscore(raw).starts_with("ltmp"))
            .collect();
        // One name per address, the first in the symbol table, chosen
        // before demangling: demangling is the costly part, and an alias's
        // name would only be thrown away.
        symbols.sort_by_key(|(address, _)| *address);
        symbols.dedup_by_key(|(address, _)| *address);
        demangle_all(&symbols, slide)
    })?;
    Ok(FunctionList::new(Arc::clone(&module.name), entries).with_base(module.base))
}

/// How many symbols a demangling thread takes at a time. Small enough that a
/// run of heavy template names does not leave one thread with all the work.
const DEMANGLE_CHUNK: usize = 2_048;

/// One `(file address, raw name)` pair as an entry at its runtime address.
fn demangled(&(file_address, raw): &(u64, &str), slide: u64) -> FunctionEntry {
    FunctionEntry {
        name: demangle(raw)
            .map(Arc::from)
            .unwrap_or_else(|| Arc::from(strip_underscore(raw))),
        address: file_address.wrapping_add(slide),
    }
}

/// Demangle `(file address, raw name)` pairs into entries at runtime
/// addresses, on every core. In no particular order.
fn demangle_all(symbols: &[(u64, &str)], slide: u64) -> Vec<FunctionEntry> {
    let entry = |symbol: &(u64, &str)| demangled(symbol, slide);
    let chunks: Vec<&[(u64, &str)]> = symbols.chunks(DEMANGLE_CHUNK).collect();
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(chunks.len());
    if threads <= 1 {
        return symbols.iter().map(entry).collect();
    }
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut entries = Vec::new();
                    while let Some(chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
                        entries.extend(chunk.iter().map(entry));
                    }
                    entries
                })
            })
            .collect();
        let mut entries = Vec::with_capacity(symbols.len());
        for worker in workers {
            match worker.join() {
                Ok(part) => entries.extend(part),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        entries
    })
}

/// Mach-O prefixes every C symbol with an underscore; nothing user-facing wants
/// to see it.
fn strip_underscore(name: &str) -> &str {
    name.strip_prefix('_').unwrap_or(name)
}

/// Demangle a Rust (legacy or v0) or Itanium C++ symbol.
///
/// Returns `None` when the name is not mangled, so the caller can tell "this is
/// already a plain name" from "this demangled to itself".
pub fn demangle(name: &str) -> Option<String> {
    let bare = strip_underscore(name);

    // Rust first: `rustc-demangle` validates both the v0 `_R` prefix and the
    // legacy `_ZN...17h<hash>E` form, so it will not claim an ordinary C++
    // symbol.
    if let Ok(demangled) = rustc_demangle::try_demangle(bare) {
        let text = format!("{demangled:#}");
        if text != bare {
            return Some(text);
        }
    }
    if bare.starts_with("_Z") {
        if let Ok(symbol) = cpp_demangle::Symbol::new(bare) {
            if let Ok(text) = symbol.demangle(&cpp_demangle::DemangleOptions::new()) {
                if text != bare {
                    return Some(text);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module(name: &str, base: u64, size: u64) -> Module {
        Module {
            name: name.into(),
            path: None,
            base,
            size,
        }
    }

    #[test]
    fn a_name_finds_its_first_symbol() {
        let names: Vec<String> = ["dup", "solo", "dup", "abc"].map(String::from).into();
        // NOTE: in table order, so `addresses[i]` is `names[i]`'s symbol.
        let addresses = [(0x30, 0), (0x10, 1), (0x20, 2), (0x40, 3)];
        let table = ModuleSymbols {
            by_name: by_name(&names, &addresses),
            addresses: addresses.into(),
            names: names.into(),
            preferred_base: 0,
        };
        assert_eq!(table.by_name.len(), 3, "one entry per name");
        assert_eq!(table.address_of("dup"), Some(0x30), "the first `dup`");
        assert_eq!(table.address_of("solo"), Some(0x10));
        assert_eq!(table.address_of("abc"), Some(0x40));
        assert_eq!(table.address_of("missing"), None);
    }

    #[test]
    fn the_module_map_finds_the_containing_module() {
        let map = ModuleMap::new(vec![
            module("libsystem.dylib", 0x1_8000_0000, 0x1000),
            module("target", 0x1_0000_0000, 0x8000),
        ]);
        assert_eq!(&*map.find(0x1_0000_3094).unwrap().name, "target");
        assert_eq!(&*map.find(0x1_8000_0004).unwrap().name, "libsystem.dylib");
        assert!(map.find(0x1_0000_8000).is_none(), "one past the end");
        assert!(map.find(0x2820_0038).is_none(), "a bogus unwound frame");
        assert!(map.is_mapped(0x1_0000_0000));
    }

    #[test]
    fn an_address_in_no_module_does_not_resolve() {
        let mut index = SymbolIndex::new(ModuleMap::new(vec![module("target", 0x1000, 0x100)]));
        assert!(index.resolve(0x9999).is_none());
    }

    #[test]
    fn a_module_with_no_file_resolves_to_module_plus_offset() {
        // This is the dyld shared cache case, and the point is that it degrades
        // to a useful answer rather than to nothing.
        let mut index = SymbolIndex::new(ModuleMap::new(vec![module(
            "libsystem_kernel.dylib",
            0x1_8000_0000,
            0x1000,
        )]));
        let frame = index.resolve(0x1_8000_0100).unwrap();
        assert_eq!(&*frame.module, "libsystem_kernel.dylib");
        assert_eq!(frame.name, None);
        assert_eq!(frame.module_offset, 0x100);
        assert_eq!(&*frame.display_name(), "libsystem_kernel.dylib+0x100");
        assert_eq!(index.failures().len(), 1);
    }

    #[test]
    fn rust_symbols_demangle_both_ways() {
        // v0, the form M0 found on an ordinary (local, non-exported) Rust fn.
        let v0 = "_RNvCsb5UiREUAzmN_11rust_target9mangled_b";
        assert_eq!(demangle(v0).as_deref(), Some("rust_target::mangled_b"));
        // legacy
        let legacy = "__ZN11rust_target9mangled_b17h0123456789abcdefE";
        assert_eq!(demangle(legacy).as_deref(), Some("rust_target::mangled_b"),);
    }

    #[test]
    fn cpp_symbols_demangle() {
        // M0's mangled C++ target used exactly this symbol.
        assert_eq!(demangle("__Z1Bv").as_deref(), Some("B()"));
    }

    #[test]
    fn plain_names_are_reported_as_unmangled() {
        assert_eq!(demangle("_B"), None);
        assert_eq!(demangle("main"), None);
        assert_eq!(strip_underscore("_B"), "B");
    }

    /// Reads the symbol table of a real Mach-O — the test binary itself — and
    /// checks that a *local* Rust symbol is found. M0's finding was that export
    /// tables are not enough; this is the regression test for it.
    #[cfg(target_os = "macos")]
    #[test]
    fn demangling_on_every_core_gives_what_one_thread_gives() {
        let exe = std::env::current_exe().expect("test binary path");
        let (mut parallel, mut serial) = with_object(&exe, |binary| {
            let symbols: Vec<(u64, &str)> = text_symbols(binary).collect();
            assert!(
                symbols.len() > DEMANGLE_CHUNK,
                "only {} symbols: not enough to share out",
                symbols.len()
            );
            let serial: Vec<_> = symbols.iter().map(|s| demangled(s, 0x1000)).collect();
            (demangle_all(&symbols, 0x1000), serial)
        })
        .expect("read own symbol table");
        // NOTE: `demangle_all` promises no order.
        let key = |e: &FunctionEntry| (e.address, Arc::clone(&e.name));
        parallel.sort_by_key(key);
        serial.sort_by_key(key);
        assert_eq!(parallel, serial);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn local_rust_symbols_are_found_in_a_real_binary() {
        let exe = std::env::current_exe().expect("test binary path");
        let table = ModuleSymbols::load(&exe).expect("read own symbol table");
        assert!(
            table.addresses.len() > 100,
            "only {} symbols; the symtab walk is not working",
            table.addresses.len()
        );

        // `a_locally_defined_marker_function` below is a private fn in this
        // crate's test binary: local, mangled, and not exported.
        let found = table
            .names
            .iter()
            .find(|name| name.contains("a_locally_defined_marker_function"));
        let name = found.expect("local symbol missing from the symbol table");
        assert!(
            demangle(name).is_some(),
            "{name} should demangle as a Rust symbol"
        );

        // And it resolves back to itself through the address lookup.
        let address = table.address_of(name).expect("found by name");
        let (resolved, offset) = table.lookup(address).expect("address lookup");
        assert_eq!(resolved, name);
        assert_eq!(offset, 0);
    }

    // Deliberately *not* `#[no_mangle]` and not `pub`: the point is to be a
    // local, v0-mangled symbol, which is the case M0 found export-table lookup
    // misses.
    /// The slide arithmetic, against a real binary.
    ///
    /// `object` reports a Mach-O's relative address base as 0, so trusting it
    /// puts every resolved address 4 GiB out for a position-independent
    /// executable. This asserts the value actually comes from `__TEXT`.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_module_preferred_base_comes_from_the_text_segment() {
        let exe = std::env::current_exe().expect("test binary path");
        let table = ModuleSymbols::load(&exe).expect("read own symbol table");
        assert_eq!(
            table.preferred_base, 0x1_0000_0000,
            "a PIE executable's __TEXT sits at 4 GiB; got {:#x}",
            table.preferred_base
        );

        // And an address resolves back to the symbol it came from, once slid.
        let name = table
            .names
            .iter()
            .find(|n| n.contains("a_locally_defined_marker_function"))
            .expect("marker symbol")
            .clone();
        let file_address = table.address_of(&name).expect("found by name");
        assert!(
            file_address > table.preferred_base,
            "symbol values are vmaddrs, not offsets"
        );

        // Pretend the module loaded with a slide, then resolve through it.
        let pretend_base = table.preferred_base + 0x4_264_000;
        let mut index = SymbolIndex::new(ModuleMap::new(vec![Module {
            name: "self".into(),
            path: Some(exe.into()),
            base: pretend_base,
            size: 0x1000_0000,
        }]));
        let slid = index.find_function(&name).expect("find by name");
        assert_eq!(slid, file_address - table.preferred_base + pretend_base);

        let frame = index.resolve(slid).expect("resolve back");
        assert_eq!(frame.raw_name.as_deref(), Some(name.as_str()));
        assert_eq!(frame.offset_into_symbol, Some(0));
        assert_eq!(frame.function_start, Some(slid));
    }

    #[inline(never)]
    fn a_locally_defined_marker_function(x: u64) -> u64 {
        std::hint::black_box(x).wrapping_mul(2654435761)
    }

    #[test]
    fn the_marker_function_is_not_optimised_away() {
        assert_eq!(a_locally_defined_marker_function(1), 2654435761);
    }

    /// Pointers to fix up at load, so the linker puts this in
    /// `__DATA_CONST,__const`: where a C++ class's static data members live,
    /// such as Qt's `staticMetaObject`.
    #[used]
    static A_LOCALLY_DEFINED_MARKER_TABLE: [&str; 2] = ["a", "b"];

    /// Issue #34: a data symbol is not a function. Offered as one, it could be
    /// instrumented, and a probe written over data can abort the target.
    #[cfg(target_os = "macos")]
    #[test]
    fn data_symbols_are_not_functions() {
        use object::{Object, ObjectSection, ObjectSymbol};

        let exe = std::env::current_exe().expect("test binary path");
        let section = with_object(&exe, |binary| {
            let symbol = binary
                .symbols()
                .find(|s| {
                    s.name()
                        .is_ok_and(|n| n.contains("A_LOCALLY_DEFINED_MARKER_TABLE"))
                })
                .expect("the marker table is in the symbol table");
            let section = binary
                .section_by_index(symbol.section_index().expect("in a section"))
                .expect("its section");
            format!(
                "{},{}",
                section.segment_name().ok().flatten().unwrap_or_default(),
                section.name().unwrap_or_default()
            )
        })
        .expect("read own symbol table");
        assert_eq!(section, "__DATA_CONST,__const", "where the test expects it");

        let symbols = with_object(&exe, |binary| {
            text_symbols(binary)
                .map(|(_, raw)| raw.to_string())
                .collect::<Vec<_>>()
        })
        .expect("read own symbol table");
        let data: Vec<_> = symbols
            .iter()
            .filter(|raw| raw.contains("A_LOCALLY_DEFINED_MARKER_TABLE"))
            .collect();
        assert!(data.is_empty(), "listed as functions: {data:?}");
        assert!(
            symbols
                .iter()
                .any(|raw| raw.contains("a_locally_defined_marker_function")),
            "a function in the same binary is still listed"
        );
    }
}
