//! The Firefox Profiler *processed profile* format, version 71.
//!
//! These are serialisation types, not model types. They hold `String` and
//! `Vec`, which nothing else in this crate does — and that is correct: a
//! [`Profile`] exists for the moment it takes to write a file or read one, and
//! never reaches the application model. The rule it would otherwise break
//! ("anything Flambé *stores* is a value") does not apply to something Flambé
//! does not store.
//!
//! # Why version 71
//!
//! Not merely because it is current. Version 71 moved `stackTable`,
//! `frameTable`, `funcTable` and `stringArray` out of each thread and into one
//! profile-global [`Shared`] object — which is exactly the shape of
//! [`Tables`](flambe_core::capture::Tables). Flambé interns strings, functions and
//! stacks once per capture, not once per thread, so an older per-thread-table
//! version would mean splitting one interner into N and reconciling them on the
//! way back. The alignment is the reason for the choice.
//!
//! The field-by-field reference is `fxprof-processed-profile` in the `samply`
//! repository, which is the writer whose output the Firefox Profiler is known
//! to accept. Two things there are easy to get wrong and are worth naming:
//! `stackTable` has no `prefix` column but a **`prefixOffset`** one, and a
//! thread's `pid` and `tid` are **strings**.
//!
//! # Leniency
//!
//! Every struct here is `#[serde(default)]`, so reading a profile that omits a
//! field we do not need succeeds instead of failing. The one field that is
//! never defaulted away is [`Meta::preprocessed_profile_version`]: a missing or
//! unexpected version is a clear refusal, because silently reading a format we
//! do not understand is the failure mode that produces a plausible wrong
//! profile.

use serde::{Deserialize, Serialize};

/// The processed-profile format version this module reads and writes.
///
/// Matches what `fxprof-processed-profile` emits. Bumping it is a deliberate
/// act: `tests/gecko.rs` asserts the number, so a change has to be made on
/// purpose and re-verified against the profiler.
pub const PROCESSED_PROFILE_VERSION: u32 = 71;

/// The legacy Gecko-format version field. The profiler ignores it in favour of
/// [`PROCESSED_PROFILE_VERSION`]; it is written because the format has always
/// carried it.
pub const GECKO_PROFILE_VERSION: u32 = 24;

/// The marker type name Flambé's instrumentation intervals carry.
pub const CALL_MARKER_TYPE: &str = "FlambeCall";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Profile {
    pub meta: Meta,
    pub libs: Vec<Lib>,
    pub shared: Shared,
    pub threads: Vec<Thread>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Meta {
    pub version: u32,
    pub preprocessed_profile_version: u32,
    /// Sampling interval in milliseconds.
    pub interval: f64,
    /// Milliseconds since the Unix epoch. Every other time in the profile is
    /// relative to this.
    pub start_time: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_time: Option<f64>,
    pub process_type: u32,
    pub product: String,
    /// 1 when stacks were obtained by walking, which is what Flambé's sampler
    /// does.
    pub stackwalk: u32,
    pub categories: Vec<Category>,
    pub marker_schema: Vec<MarkerSchema>,
    /// True: Flambé resolves symbols itself, so the profiler must not try to.
    pub symbolicated: bool,
    /// True: every frame is native. Flambé has no JS frames to distinguish.
    pub uses_only_one_stack_type: bool,
    pub sample_units: SampleUnits,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oscpu: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// Everything about a capture the processed format has nowhere to put.
    ///
    /// A private extension: the Firefox Profiler ignores `meta` keys it does not
    /// know, so a profile carrying this is still an ordinary Gecko profile to
    /// everyone else — and a complete Flambé capture to us. See the module docs
    /// of [`crate::gecko`] for exactly which claims that does and does not
    /// support.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flambe: Option<FlambeMeta>,
}

/// Flambé's own capture metadata, carried in `meta.flambe`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FlambeMeta {
    /// Which backend produced the capture.
    pub backend: String,
    /// Capture-clock time recording began, in nanoseconds.
    pub started_at: u64,
    /// The capture-clock instant that this profile's relative milliseconds
    /// count from.
    ///
    /// Gecko times are milliseconds from the start of the profile, and the
    /// capture clock counts nanoseconds from boot. Recording the origin is what
    /// lets a Flambé reader put the timestamps back exactly where they were
    /// instead of rebasing the capture to zero.
    pub origin_nanos: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frozen_at: Option<u64>,
    /// Cost of one instrumented boundary, in nanoseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_cost_nanos: Option<f64>,
    /// Indices into `shared.funcTable` of the functions that were instrumented.
    pub instrumented: Vec<u32>,
    /// Events the backend produced that the capture could not keep. Non-zero
    /// means the profile is incomplete and must say so.
    pub dropped: u64,
    pub threads: Vec<FlambeThread>,
    /// Each function's offset from its module's preferred base, indexed like
    /// `shared.funcTable`.
    ///
    /// This is part of a function's identity (see
    /// [`FunctionTable`](flambe_core::intern::FunctionTable)), so it has to come back.
    /// The standard place for it is `frameTable.address`, but in v71 an address
    /// only counts when it comes with a `lib`, and Flambé writes no libs, so
    /// the offset goes here instead.
    pub module_offsets: Vec<Option<u64>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FlambeThread {
    pub tid: u32,
    /// True when the thread belongs to the instrumentation agent rather than to
    /// the program being profiled.
    pub is_agent: bool,
    pub first_seen: u64,
    pub last_seen: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SampleUnits {
    pub time: String,
    pub event_delay: String,
    // NOTE: `camelCase` would spell this `threadCpuDelta`, which the profiler
    // does not recognise; it then throws "Unhandled threadCPUDelta unit".
    #[serde(rename = "threadCPUDelta")]
    pub thread_cpu_delta: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Category {
    pub name: String,
    pub color: String,
    pub subcategories: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MarkerSchema {
    pub name: String,
    pub display: Vec<String>,
    pub fields: Vec<MarkerSchemaField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tooltip_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chart_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MarkerSchemaField {
    pub key: String,
    pub label: String,
    pub format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub searchable: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Lib {
    pub name: String,
    pub path: String,
    pub debug_name: String,
    pub debug_path: String,
    pub breakpad_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
}

/// The profile-global tables. See the module docs for why this shape is the
/// reason version 71 is the right target.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Shared {
    pub stack_table: StackTable,
    pub frame_table: FrameTable,
    pub func_table: FuncTable,
    pub native_symbols: NativeSymbols,
    pub resource_table: ResourceTable,
    pub sources: SourceTable,
    pub source_location_table: SourceLocationTable,
    pub string_array: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StackTable {
    pub length: usize,
    /// `index - prefix_index`, or `0` for a root. **Not** a prefix index: a
    /// naive reader that treats this as one produces a plausible, wrong tree.
    pub prefix_offset: Vec<u32>,
    pub frame: Vec<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FrameTable {
    pub length: usize,
    /// Which of the optional columns hold a real value in each row, as
    /// [`frame_flag`] bits. A column whose bit is unset holds a placeholder (we
    /// write 0) that readers must ignore.
    pub flags: Vec<u8>,
    pub func: Vec<u32>,
    pub category: Vec<u32>,
    pub subcategory: Vec<u32>,
    pub line: Vec<i64>,
    pub column: Vec<i64>,
    pub address: Vec<i64>,
    pub lib: Vec<i64>,
    pub native_symbol: Vec<i64>,
    // NOTE: the profiler spells it `innerWindowID`; `camelCase` would not.
    #[serde(rename = "innerWindowID")]
    pub inner_window_id: Vec<f64>,
    pub original_location: Vec<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FuncTable {
    pub length: usize,
    pub name: Vec<u32>,
    #[serde(rename = "isJS")]
    pub is_js: Vec<bool>,
    #[serde(rename = "relevantForJS")]
    pub relevant_for_js: Vec<bool>,
    /// Index into [`ResourceTable`], or `-1`.
    pub resource: Vec<i64>,
    pub source: Vec<Option<u32>>,
    pub line_number: Vec<Option<u32>>,
    pub column_number: Vec<Option<u32>>,
    pub original_location: Vec<Option<u32>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ResourceTable {
    pub length: usize,
    pub name: Vec<u32>,
    pub host: Vec<Option<u32>>,
    /// `1` is a library, which is the only kind Flambé produces.
    #[serde(rename = "type")]
    pub kind: Vec<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct NativeSymbols {
    pub length: usize,
    pub address: Vec<i64>,
    pub function_size: Vec<Option<u64>>,
    pub lib_index: Vec<i64>,
    pub name: Vec<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SourceTable {
    pub length: usize,
    pub id: Vec<Option<u32>>,
    pub filename: Vec<Option<u32>>,
    pub start_line: Vec<Option<u32>>,
    pub start_column: Vec<Option<u32>>,
    #[serde(rename = "sourceMapURL")]
    pub source_map_url: Vec<Option<u32>>,
    pub content: Vec<Option<u32>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SourceLocationTable {
    pub length: usize,
    pub source: Vec<Option<u32>>,
    pub line: Vec<Option<u32>>,
    pub column: Vec<Option<u32>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Thread {
    pub name: String,
    pub is_main_thread: bool,
    pub process_type: String,
    pub process_name: String,
    pub process_startup_time: f64,
    pub process_shutdown_time: Option<f64>,
    pub register_time: f64,
    pub unregister_time: Option<f64>,
    pub paused_ranges: Vec<serde_json::Value>,
    /// A string in this format, not a number.
    pub pid: String,
    /// A string in this format, not a number.
    pub tid: String,
    pub show_markers_in_timeline: bool,
    pub samples: SamplesTable,
    pub markers: MarkerTable,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SamplesTable {
    pub length: usize,
    pub weight_type: String,
    pub stack: Vec<Option<u32>>,
    pub weight: Vec<i64>,
    #[serde(rename = "threadCPUDelta")]
    pub thread_cpu_delta: Vec<Option<f64>>,
    /// Milliseconds since the previous sample; the first is since
    /// [`Meta::start_time`]. This is what the reference writer emits.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub time_deltas: Vec<f64>,
    /// Absolute milliseconds since [`Meta::start_time`]. Accepted on the way in
    /// for profiles that carry it instead of `timeDeltas`; never written.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub time: Vec<f64>,
}

impl SamplesTable {
    /// Absolute sample times in milliseconds, from whichever column the profile
    /// carries.
    pub fn times(&self) -> Vec<f64> {
        if !self.time.is_empty() {
            return self.time.clone();
        }
        let mut out = Vec::with_capacity(self.time_deltas.len());
        let mut running = 0.0;
        for delta in &self.time_deltas {
            running += delta;
            out.push(running);
        }
        out
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MarkerTable {
    pub length: usize,
    pub category: Vec<u32>,
    pub data: Vec<Option<serde_json::Value>>,
    /// Zero where absent, which is what the reference writer emits.
    pub end_time: Vec<f64>,
    pub name: Vec<u32>,
    /// 0 instant, 1 interval, 2 interval start, 3 interval end.
    pub phase: Vec<u8>,
    pub start_time: Vec<f64>,
}

/// Marker phases, named rather than spelled as bare integers at the call sites.
pub mod phase {
    pub const INSTANT: u8 = 0;
    pub const INTERVAL: u8 = 1;
    pub const INTERVAL_START: u8 = 2;
    pub const INTERVAL_END: u8 = 3;
}

/// The `frameTable.flags` bits, as of version 71.
///
/// From the profiler's `FrameFlag` enum, and the snapshot of it in its v71
/// upgrader (`processed-profile-versioning.ts`). They replace v70's in-band
/// `null` and `-1` sentinels.
pub mod frame_flag {
    pub const IS_INLINED: u8 = 1 << 0;
    /// `address` *and* `lib` are meaningful. One bit covers both: an address
    /// only means something relative to a library.
    pub const HAS_ADDRESS: u8 = 1 << 1;
    /// `category` and `subcategory` are meaningful. Without it a frame takes its
    /// caller's category, and a root frame the default one.
    pub const HAS_CATEGORY: u8 = 1 << 2;
    pub const HAS_NATIVE_SYMBOL: u8 = 1 << 3;
    pub const HAS_LINE: u8 = 1 << 4;
    pub const HAS_COLUMN: u8 = 1 << 5;
    pub const HAS_ORIGINAL_LOCATION: u8 = 1 << 6;
}

/// Category indices, in the order [`categories`] returns them.
pub mod category {
    pub const OTHER: u32 = 0;
    pub const INSTRUMENTED: u32 = 1;
    pub const PROFILER_OVERHEAD: u32 = 2;
}

/// The category list Flambé writes.
///
/// Categories are invented at export. Flambé's model has no notion of one, and
/// M2 is not where it acquires one — these exist so the profiler can colour a
/// frame by whether we instrumented it, which is the distinction that actually
/// matters here.
pub fn categories() -> Vec<Category> {
    vec![
        Category {
            name: "Other".into(),
            color: "grey".into(),
            subcategories: vec!["Other".into()],
        },
        Category {
            name: "Instrumented".into(),
            color: "yellow".into(),
            subcategories: vec!["Other".into()],
        },
        Category {
            name: "Profiler overhead".into(),
            color: "orange".into(),
            subcategories: vec!["Other".into()],
        },
    ]
}

/// The schema for the markers that carry instrumentation intervals.
pub fn call_marker_schema() -> MarkerSchema {
    MarkerSchema {
        name: CALL_MARKER_TYPE.into(),
        display: vec![
            "marker-chart".into(),
            "marker-table".into(),
            "timeline-overview".into(),
        ],
        fields: vec![
            MarkerSchemaField {
                key: "function".into(),
                label: "Function".into(),
                format: "string".into(),
                searchable: Some(true),
            },
            MarkerSchemaField {
                key: "depth".into(),
                label: "Nesting depth".into(),
                format: "integer".into(),
                searchable: None,
            },
        ],
        tooltip_label: Some("{marker.data.function}".into()),
        table_label: Some("{marker.data.function}".into()),
        chart_label: Some("{marker.data.function}".into()),
        description: Some(
            "An exact function call, measured by instrumenting the running \
             target — not inferred from samples."
                .into(),
        ),
    }
}
