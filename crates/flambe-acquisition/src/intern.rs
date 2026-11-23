//! Interning for the capture's hot path.
//!
//! Instrumentation events arrive faster than anything else in this project, so
//! nothing in a capture stores a `String` or a `Vec` per event. A name becomes a
//! [`Symbol`], a function becomes a [`FuncId`], and a whole call stack becomes a
//! single [`StackId`] — all of them 32-bit indices.
//!
//! The stack table is a **prefix tree**: a stack is a leaf frame plus a pointer
//! to its caller's stack. Two stacks sharing a prefix share the nodes for it, so
//! a million samples of a deep stack cost a million `StackId`s and no more nodes
//! than the program has distinct paths. This is also exactly the shape the Gecko
//! processed format uses for its `stackTable`, so M2's export is a projection
//! rather than a conversion.
//!
//! # Value semantics
//!
//! Every table here is built from [`rpds`] persistent structures, not `Vec` and
//! `HashMap`, because the tables live inside a [`Capture`](crate::capture::Capture)
//! and a capture is a *value*: it is cloned every time one is published to the
//! application. With `HashMap` the first ingest after each publish deep-cloned the
//! whole table — cost proportional to the number of distinct functions and stacks,
//! paid at UI rate. Persistent structures make that clone structural sharing, so
//! the cost is proportional to what actually changed.
//!
//! The per-event row array in [`EventLog`](crate::event::EventLog) is the one
//! deliberate exception; see that module.

use std::sync::Arc;

/// An interned string. Index into a [`StringInterner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Symbol(pub u32);

/// An interned function. Index into a [`FunctionTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FuncId(pub u32);

/// An interned call stack. Index into a [`StackTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StackId(pub u32);

/// Deduplicating string storage.
#[derive(Debug, Default, Clone)]
pub struct StringInterner {
    strings: rpds::VectorSync<Arc<str>>,
    index: rpds::HashTrieMapSync<Arc<str>, Symbol>,
}

impl StringInterner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, s: &str) -> Symbol {
        if let Some(&symbol) = self.index.get(s) {
            return symbol;
        }
        let symbol = Symbol(self.strings.len() as u32);
        let shared: Arc<str> = s.into();
        self.strings.push_back_mut(Arc::clone(&shared));
        self.index.insert_mut(shared, symbol);
        symbol
    }

    pub fn resolve(&self, symbol: Symbol) -> Option<&str> {
        self.strings.get(symbol.0 as usize).map(|s| &**s)
    }

    pub fn len(&self) -> usize {
        self.strings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }
}

/// What we know about one function.
///
/// `address` is the runtime address in the target, which is what an
/// instrumentation probe and a sampled frame both report. `module_offset` is the
/// same location expressed against its module's preferred base, so it survives
/// ASLR and is what a saved capture should carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    /// Demangled where we could, raw otherwise.
    pub name: Symbol,
    /// The mangled symbol, when it differed from `name`.
    pub raw_name: Option<Symbol>,
    /// The module the function lives in, e.g. `libsystem_c.dylib`.
    pub module: Symbol,
    /// Runtime start address, when known.
    pub address: Option<u64>,
    /// Offset of `address` from the module's base where it was loaded: the
    /// same in every run, wherever ASLR put the module.
    pub module_offset: Option<u64>,
}

/// Deduplicating function storage, keyed on identity rather than on name.
///
/// Keyed on `(module, module_offset)` and not on the name because two distinct
/// static functions in different translation units genuinely share a name, and
/// merging them would make the call tree lie. Functions we could not place at an
/// address fall back to name identity, which is the best available.
#[derive(Debug, Default, Clone)]
pub struct FunctionTable {
    functions: rpds::VectorSync<Function>,
    by_location: rpds::HashTrieMapSync<(Symbol, u64), FuncId>,
    by_name: rpds::HashTrieMapSync<(Symbol, Symbol), FuncId>,
}

impl FunctionTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn intern(&mut self, function: Function) -> FuncId {
        if let Some(offset) = function.module_offset {
            if let Some(&id) = self.by_location.get(&(function.module, offset)) {
                return id;
            }
        } else if let Some(&id) = self.by_name.get(&(function.module, function.name)) {
            return id;
        }

        let id = FuncId(self.functions.len() as u32);
        match function.module_offset {
            Some(offset) => {
                self.by_location.insert_mut((function.module, offset), id);
            }
            None => {
                self.by_name
                    .insert_mut((function.module, function.name), id);
            }
        }
        self.functions.push_back_mut(function);
        id
    }

    pub fn get(&self, id: FuncId) -> Option<&Function> {
        self.functions.get(id.0 as usize)
    }

    /// Give a function a better name than it was interned with.
    ///
    /// Identity is `(module, offset)`, not the name, so renaming is not a
    /// re-identification. This exists because symbolication happens in two
    /// passes: from disk first, and then — for code with no file to read — by
    /// asking the live target, which happens after the frame is already interned.
    pub fn rename(&mut self, id: FuncId, name: Symbol, raw_name: Option<Symbol>) -> bool {
        match self.functions.get_mut(id.0 as usize) {
            Some(function) => {
                function.name = name;
                function.raw_name = raw_name;
                true
            }
            None => false,
        }
    }

    pub fn len(&self) -> usize {
        self.functions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.functions.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (FuncId, &Function)> {
        self.functions
            .iter()
            .enumerate()
            .map(|(i, f)| (FuncId(i as u32), f))
    }
}

/// One node of the stack prefix tree: a frame, and the stack of its caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StackNode {
    pub prefix: Option<StackId>,
    pub frame: FuncId,
}

/// Deduplicating call-stack storage.
#[derive(Debug, Default, Clone)]
pub struct StackTable {
    nodes: rpds::VectorSync<StackNode>,
    index: rpds::HashTrieMapSync<(Option<StackId>, FuncId), StackId>,
}

impl StackTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Extend `prefix` (the caller's stack) by one frame.
    pub fn push(&mut self, prefix: Option<StackId>, frame: FuncId) -> StackId {
        if let Some(&id) = self.index.get(&(prefix, frame)) {
            return id;
        }
        let id = StackId(self.nodes.len() as u32);
        self.nodes.push_back_mut(StackNode { prefix, frame });
        self.index.insert_mut((prefix, frame), id);
        id
    }

    /// Intern a whole stack given **outermost-first** (`main` first, leaf last).
    ///
    /// Returns `None` for an empty stack: there is no such thing as a sample of
    /// no frames, and returning a valid-looking id for one would put a phantom
    /// root in every projection.
    pub fn intern_outermost_first(&mut self, frames: &[FuncId]) -> Option<StackId> {
        let mut current = None;
        for &frame in frames {
            current = Some(self.push(current, frame));
        }
        current
    }

    /// Intern a whole stack given **leaf-first**, which is the order an unwinder
    /// naturally produces.
    pub fn intern_leaf_first(&mut self, frames: &[FuncId]) -> Option<StackId> {
        let mut current = None;
        for &frame in frames.iter().rev() {
            current = Some(self.push(current, frame));
        }
        current
    }

    pub fn get(&self, id: StackId) -> Option<StackNode> {
        self.nodes.get(id.0 as usize).copied()
    }

    /// Walk a stack from its leaf outwards.
    pub fn frames_leaf_first(&self, id: StackId) -> impl Iterator<Item = FuncId> + '_ {
        let mut next = Some(id);
        std::iter::from_fn(move || {
            let node = self.get(next?)?;
            next = node.prefix;
            Some(node.frame)
        })
    }

    pub fn depth(&self, id: StackId) -> usize {
        self.frames_leaf_first(id).count()
    }

    /// Every node in interning order.
    ///
    /// A node's prefix is always interned before it, so this order is
    /// topological: a consumer that writes nodes out as it goes can refer to a
    /// prefix by an index it has already emitted. The Gecko `stackTable`
    /// depends on exactly that.
    pub fn iter(&self) -> impl Iterator<Item = (StackId, StackNode)> + '_ {
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, node)| (StackId(i as u32), *node))
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn func(names: &mut StringInterner, name: &str, offset: u64) -> Function {
        Function {
            name: names.intern(name),
            raw_name: None,
            module: names.intern("target"),
            address: Some(0x1_0000_0000 + offset),
            module_offset: Some(offset),
        }
    }

    #[test]
    fn strings_intern_by_value() {
        let mut i = StringInterner::new();
        let a = i.intern("renderFrame");
        let b = i.intern("renderFrame");
        let c = i.intern("updateScene");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(i.resolve(a), Some("renderFrame"));
        assert_eq!(i.len(), 2);
    }

    #[test]
    fn functions_intern_on_location_not_name() {
        let mut names = StringInterner::new();
        let mut table = FunctionTable::new();

        let a = table.intern(func(&mut names, "helper", 0x100));
        let b = table.intern(func(&mut names, "helper", 0x100));
        assert_eq!(a, b, "same module and offset is the same function");

        // Two static functions in different translation units, same name.
        let c = table.intern(func(&mut names, "helper", 0x200));
        assert_ne!(a, c, "same name at a different address is not the same fn");
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn unplaceable_functions_fall_back_to_name_identity() {
        let mut names = StringInterner::new();
        let mut table = FunctionTable::new();
        let unknown = Function {
            name: names.intern("<unknown>"),
            raw_name: None,
            module: names.intern("???"),
            address: None,
            module_offset: None,
        };
        let a = table.intern(unknown.clone());
        let b = table.intern(unknown);
        assert_eq!(a, b);
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn stacks_share_their_prefixes() {
        let mut names = StringInterner::new();
        let mut funcs = FunctionTable::new();
        let mut stacks = StackTable::new();

        let main = funcs.intern(func(&mut names, "main", 0x10));
        let a = funcs.intern(func(&mut names, "A", 0x20));
        let b = funcs.intern(func(&mut names, "B", 0x30));
        let c = funcs.intern(func(&mut names, "C", 0x40));

        let abc = stacks.intern_outermost_first(&[main, a, b, c]).unwrap();
        let ab = stacks.intern_outermost_first(&[main, a, b]).unwrap();
        // main -> A -> B is a prefix of main -> A -> B -> C, so it already exists.
        assert_eq!(stacks.len(), 4, "four nodes, not seven");
        assert_eq!(stacks.get(abc).unwrap().prefix, Some(ab));
        assert_eq!(stacks.depth(abc), 4);

        let leaf_first: Vec<_> = stacks.frames_leaf_first(abc).collect();
        assert_eq!(leaf_first, vec![c, b, a, main]);
    }

    #[test]
    fn the_two_intern_orders_agree() {
        let mut names = StringInterner::new();
        let mut funcs = FunctionTable::new();
        let mut stacks = StackTable::new();
        let main = funcs.intern(func(&mut names, "main", 0x10));
        let a = funcs.intern(func(&mut names, "A", 0x20));

        let outer = stacks.intern_outermost_first(&[main, a]).unwrap();
        let leaf = stacks.intern_leaf_first(&[a, main]).unwrap();
        assert_eq!(outer, leaf);
    }

    #[test]
    fn nodes_iterate_in_an_order_where_every_prefix_comes_first() {
        let mut names = StringInterner::new();
        let mut funcs = FunctionTable::new();
        let mut stacks = StackTable::new();
        let main = funcs.intern(func(&mut names, "main", 0x10));
        let a = funcs.intern(func(&mut names, "A", 0x20));
        let b = funcs.intern(func(&mut names, "B", 0x30));
        stacks.intern_outermost_first(&[main, a, b]).unwrap();

        // The property a columnar export relies on: a prefix is always at a
        // lower index than the node that names it.
        for (id, node) in stacks.iter() {
            if let Some(prefix) = node.prefix {
                assert!(prefix.0 < id.0, "{prefix:?} must precede {id:?}");
            }
        }
        assert_eq!(stacks.iter().count(), stacks.len());
    }

    #[test]
    fn an_empty_stack_is_not_a_stack() {
        let mut stacks = StackTable::new();
        assert_eq!(stacks.intern_outermost_first(&[]), None);
        assert_eq!(stacks.intern_leaf_first(&[]), None);
        assert!(stacks.is_empty());
    }
}
