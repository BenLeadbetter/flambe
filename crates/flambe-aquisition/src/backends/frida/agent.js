// Flambé acquisition agent (M1).
//
// Loaded into the target by the Frida backend. It owns both halves of the
// event stream and puts them on one clock:
//
//   * instrumentation -- Interceptor probes whose body is compiled C, writing
//     entry/return records into a ring buffer;
//   * thread states   -- a native thread inside the target that polls each of
//     the target's threads for its run state into a second ring buffer. It
//     never suspends a thread and never walks a stack: the views draw
//     instrumented calls only (docs/design.md, the 2026-11-13 direction change), so
//     the thread lanes are all this half feeds.
//
// Both stamp `clock_gettime_nsec_np(CLOCK_UPTIME_RAW)` and identify threads by
// Mach thread port, so no conversion is needed between them -- which is the
// whole point. See docs/m1-acquisition.md.
//
// Three constraints from the M0 spike are load-bearing here and should not be
// "simplified" away:
//
//   1. Probe bodies are compiled C, never JavaScript callbacks. A JS probe
//      measured ~20x the cost and puts the profile in reach of lying.
//   2. Events are *pulled* by the host through rpc.exports. The frida crate's
//      streaming send() path is unsound in 0.17.2.
//   3. Resolution must be able to walk the symbol table, not just exports; an
//      ordinary Rust function is a local symbol. The host does this from the
//      Mach-O on disk, and calls back here only for code with no file to read
//      (the dyld shared cache).

'use strict';

const CLOCK_UPTIME_RAW = 8;

// The two rings -- instrumentation events and thread states -- are laid out by
// the host (`shared/ring.rs` is the contract) in memory it shares with us, and
// read by the host where they lie: no event crosses the RPC boundary. `setup`
// is told where they are. Each is a 64-byte header, then fixed 24-byte records:
//
//   header  0 magic u32   4 version u32   8 capacity u32   12 record_size u32
//          16 head u64 (atomic: slots ever reserved)
//   record  0 tag u32   4 value u32   8 thread u32   12 seq u32   16 ts u64
//
// A writer reserves slot n by bumping `head`, fills the record in, and only
// then stores seq = n + 1. That last store is what tells the reader the
// record is whole. Fixed-size slots, so a wrap is an integer comparison and is
// reported as dropped rather than hidden.
const RING_MAGIC = 0x42524c46;  // "FLRB", little-endian
const RING_VERSION = 1;
const HEADER_SIZE = 64;
const HEAD_OFFSET = 16;
const REC_SIZE = 24;
const SEQ_OFFSET = 12;

// Threads the poller must not report: its own, and Frida's. See denyList().
const MAX_DENY = 64;

// <mach/thread_info.h>: THREAD_EXTENDED_INFO, whose struct ends in the name a
// thread gave itself with pthread_setname_np. 112 bytes, so 28 natural_t.
const THREAD_EXTENDED_INFO = 5;
const THREAD_EXTENDED_INFO_COUNT = 28;
const PTH_NAME_OFFSET = 48;
const MAX_THREAD_NAME = 64;

const probes = new Map();     // name/address key -> {listener, index}
const probeNames = [];        // index -> label, for the host's records

let cm = null;
// 'shm' when the rings are in memory the host maps, 'rpc' when they are in
// ours and `drain` carries them across.
let transport = null;
let irecords = null;
let ihead = null;
let icap = 0;
let ireadCursor = 0;

let precords = null;
let phead = null;
let pcap = 0;
let preadCursor = 0;

let denyList = null;
let denyCount = null;
let pollerStop = null;
let pollerRunning = null;
let intervalUs = null;

// Thread names as last reported to the host, so each is sent once and again
// only if it changes. See threadNames().
const reportedNames = new Map();  // Mach thread port -> name
let unreportedNames = {};

let t0 = null;
let natives = {};

function cSource(icapacity, pcapacity) {
  return `
#include <gum/guminterceptor.h>

#define ICAPACITY ${icapacity}
#define IMASK (ICAPACITY - 1)
#define PCAPACITY ${pcapacity}
#define PMASK (PCAPACITY - 1)
#define MAX_DENY ${MAX_DENY}
#define CLOCK_UPTIME_RAW ${CLOCK_UPTIME_RAW}

/* <mach/thread_info.h> */
#define THREAD_BASIC_INFO 3
#define THREAD_BASIC_INFO_COUNT 10

typedef struct {
  guint32 kind;      /* 0 = enter, 1 = leave */
  guint32 index;     /* which instrumented function */
  guint32 thread;    /* Mach thread port */
  volatile gint seq; /* slot + 1 once the record is whole; see commit() */
  guint64 ts;        /* CLOCK_UPTIME_RAW nanoseconds */
} IRec;

typedef struct {
  guint32 state;     /* TH_STATE_*, or 0 when thread_info failed */
  guint32 pad;
  guint32 thread;
  volatile gint seq;
  guint64 ts;
} PRec;

typedef struct {
  gint32 user_time[2];
  gint32 system_time[2];
  gint32 cpu_usage;
  gint32 policy;
  gint32 run_state;
  gint32 flags;
  gint32 suspend_count;
  gint32 sleep_time;
} BasicInfo;

extern IRec irecords[];
extern volatile gssize ihead;
extern PRec precords[];
extern volatile gssize phead;
extern guint32 deny_list[];
extern gint deny_count;
extern gint poller_stop;
extern gint poller_running;
extern gint interval_us;

extern guint64 clock_gettime_nsec_np (int clock_id);
extern guint mach_task_self (void);
extern guint mach_thread_self (void);
extern int task_threads (guint task, guint ** list, guint * count);
extern int thread_info (guint thread, int flavor, void * info, guint * count);
extern int mach_port_deallocate (guint task, guint name);
extern int vm_deallocate (guint task, gpointer address, gsize size);
extern int pthread_create (gpointer * thread, gpointer attr,
                           gpointer (* start) (gpointer), gpointer arg);
extern int usleep (guint usec);

/*
 * glib's g_atomic_int_get/set are macros over compiler builtins that tcc does
 * not have; g_atomic_int_add is a real function and does resolve. Aligned
 * 32-bit loads and stores are atomic on arm64, and every use below is a flag
 * or a counter where only atomicity -- not ordering with other data -- is
 * required, so a volatile access is the correct primitive rather than a
 * weakening of one.
 */
static gint
flag_get (volatile gint * p)
{
  return *p;
}

static void
flag_set (volatile gint * p, gint value)
{
  *p = value;
}

/* ------------------------------------------------------------------- rings */

/*
 * Reserve the next slot of a ring. glib's atomic add is a full barrier, which
 * the reader relies on: a slot is never overwritten before the reservation
 * that overwrites it is visible.
 *
 * NOTE: the parentheses call glib's function rather than a macro of the same
 * name, which would expand to compiler builtins that tcc does not have.
 */
static gssize
reserve (volatile gssize * head)
{
  return (gssize) (g_atomic_pointer_add) (head, 1);
}

/*
 * Mark a filled-in record whole: seq = slot + 1, with a barrier before it so
 * every field is visible before the reader sees seq move.
 *
 * NOTE: a release store is all this needs, but the CModule headers have no
 * atomic store tcc can compile and glib's g_atomic_int_set is not exported to
 * CModules. An atomic add is both available and a full barrier, and only this
 * writer touches the slot until it is reused a lap later, so adding the
 * difference stores the value.
 */
static void
commit (volatile gint * seq, gssize slot)
{
  gint now = *seq;
  g_atomic_int_add (seq, (gint) ((guint32) (slot + 1) - (guint32) now));
}

/* ------------------------------------------------------------------ probes */

static void
push_event (guint32 kind, GumInvocationContext * ic)
{
  gssize slot = reserve (&ihead);
  IRec * r = &irecords[slot & IMASK];
  r->kind = kind;
  r->index = GPOINTER_TO_UINT (gum_invocation_context_get_listener_function_data (ic));
  r->thread = gum_invocation_context_get_thread_id (ic);
  r->ts = clock_gettime_nsec_np (CLOCK_UPTIME_RAW);
  commit (&r->seq, slot);
}

void onEnter (GumInvocationContext * ic) { push_event (0, ic); }
void onLeave (GumInvocationContext * ic) { push_event (1, ic); }

/* ------------------------------------------------------------------ poller */

static gboolean
is_denied (guint thread)
{
  gint n = flag_get (&deny_count);
  gint i;

  if (n > MAX_DENY)
    n = MAX_DENY;
  for (i = 0; i != n; i++)
  {
    if (deny_list[i] == thread)
      return TRUE;
  }
  return FALSE;
}

/*
 * Record one thread's run state.
 *
 * NOTE: thread_info only, never thread_suspend. A suspended thread reports
 * TH_STATE_WAITING -- it is waiting on us -- and suspending every thread at
 * 1 kHz is a cost the thread lanes have no use for.
 */
static void
poll_thread (guint thread, guint64 ts)
{
  BasicInfo info;
  guint info_count = THREAD_BASIC_INFO_COUNT;
  gssize slot;
  PRec * r;

  if (thread_info (thread, THREAD_BASIC_INFO, &info, &info_count) != 0)
    info.run_state = 0;

  slot = reserve (&phead);
  r = &precords[slot & PMASK];
  r->ts = ts;
  r->thread = thread;
  r->state = (guint32) info.run_state;
  commit (&r->seq, slot);
}

static gpointer
poller_main (gpointer data)
{
  guint task = mach_task_self ();
  guint self = mach_thread_self ();
  guint64 next_tick = clock_gettime_nsec_np (CLOCK_UPTIME_RAW);

  (void) data;

  while (flag_get (&poller_stop) == 0)
  {
    guint * threads = NULL;
    guint count = 0;
    guint64 now;

    if (task_threads (task, &threads, &count) == 0)
    {
      guint64 ts = clock_gettime_nsec_np (CLOCK_UPTIME_RAW);
      guint i;

      for (i = 0; i != count; i++)
      {
        guint thread = threads[i];

        if (thread != self && !is_denied (thread))
          poll_thread (thread, ts);
        mach_port_deallocate (task, thread);
      }
      vm_deallocate (task, threads, count * sizeof (guint));
    }

    /*
     * Pace against an absolute deadline, not "sleep N after each pass", so the
     * poll rate does not drift with how long a pass took. If we have fallen
     * behind, reset the deadline instead of bursting to catch up.
     */
    next_tick += (guint64) flag_get (&interval_us) * 1000;
    now = clock_gettime_nsec_np (CLOCK_UPTIME_RAW);
    if (next_tick > now)
      usleep ((guint) ((next_tick - now) / 1000));
    else
      next_tick = now;
  }

  flag_set (&poller_running, 0);
  return NULL;
}

void
flambe_start_poller (void)
{
  gpointer thread;

  if (flag_get (&poller_running) != 0)
    return;
  flag_set (&poller_stop, 0);
  flag_set (&poller_running, 1);
  if (pthread_create (&thread, NULL, poller_main, NULL) != 0)
    flag_set (&poller_running, 0);
}

void
flambe_stop_poller (void)
{
  flag_set (&poller_stop, 1);
}
`;
}

function findGlobalExport(name) {
  if (typeof Module.getGlobalExportByName === 'function') {
    return Module.getGlobalExportByName(name);
  }
  return Module.getExportByName(null, name);
}

const NATIVE_SYMBOLS = [
  'clock_gettime_nsec_np', 'mach_task_self', 'mach_thread_self', 'task_threads',
  'thread_info', 'mach_port_deallocate', 'vm_deallocate', 'pthread_create',
  'usleep',
];

// Per-module symbol tables, read in-process and cached: enumerating a module's
// symbols costs milliseconds, and a capture touches the same handful of modules
// over and over.
const symbolTables = new Map();

function symbolTableFor(m) {
  const key = m.base.toString();
  let table = symbolTables.get(key);
  if (table !== undefined) return table;
  try {
    table = m.enumerateSymbols()
             .filter(function (s) { return s.address !== null && !s.address.isNull(); })
             .map(function (s) { return { address: s.address, name: s.name }; })
             .sort(function (a, b) { return a.address.compare(b.address); });
  } catch (e) {
    table = [];
  }
  symbolTables.set(key, table);
  return table;
}

function lookupSymbol(table, address) {
  let lo = 0, hi = table.length;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (table[mid].address.compare(address) <= 0) lo = mid + 1;
    else hi = mid;
  }
  return lo === 0 ? null : table[lo - 1];
}

function moduleList() {
  return Process.enumerateModules().map(function (m) {
    return { name: m.name, path: m.path || null,
             base: m.base.toString(), size: m.size };
  });
}

/*
 * Which Mach threads must the poller leave out?
 *
 * `Process.enumerateThreads()` reports the target's threads and hides Frida's
 * own; `task_threads()` in the C poller sees everything. The difference is
 * exactly Frida's thread pool, so the deny-list is that difference, recomputed
 * whenever the host drains over RPC or asks (`refreshDeny`). Recomputing
 * matters: if Frida grows its pool mid-session, those threads would otherwise
 * start appearing in the profile as threads of the program under test.
 */
function refreshDenyList() {
  if (denyList === null) return 0;
  const task = natives.mach_task_self();
  const listPtr = Memory.alloc(Process.pointerSize);
  const countPtr = Memory.alloc(4);
  if (natives.task_threads(task, listPtr, countPtr) !== 0) return 0;

  const array = listPtr.readPointer();
  const count = countPtr.readU32();
  const all = [];
  for (let i = 0; i < count; i++) all.push(array.add(i * 4).readU32());

  const visible = new Set(Process.enumerateThreads().map(function (t) { return t.id; }));
  const denied = all.filter(function (id) { return !visible.has(id); });
  for (const id of all) {
    if (visible.has(id)) noteName(id);
  }

  // Release the send rights task_threads just handed us, and the array itself.
  for (const id of all) natives.mach_port_deallocate(task, id);
  natives.vm_deallocate(task, array, count * 4);

  const n = Math.min(denied.length, MAX_DENY);
  for (let i = 0; i < n; i++) denyList.add(i * 4).writeU32(denied[i]);
  denyCount.writeS32(n);
  return n;
}

/*
 * Read one thread's name, and keep it for the host if it is new or changed.
 *
 * NOTE: thread_info reads the kernel's copy of the name from the port; it does
 * not stop or touch the thread. This runs at the deny-list's rate, about once
 * a second, not the poller's, so the C poller does no extra work.
 */
function noteName(thread) {
  const info = Memory.alloc(THREAD_EXTENDED_INFO_COUNT * 4);
  const count = Memory.alloc(4);
  count.writeU32(THREAD_EXTENDED_INFO_COUNT);
  if (natives.thread_info(thread, THREAD_EXTENDED_INFO, info, count) !== 0) return;
  const at = info.add(PTH_NAME_OFFSET);
  let length = 0;
  while (length < MAX_THREAD_NAME && at.add(length).readU8() !== 0) length++;
  if (length === 0) return;
  let name;
  try {
    name = at.readUtf8String(length);
  } catch (e) {
    return;  // not UTF-8: a name we cannot show is no name
  }
  if (name === null || reportedNames.get(thread) === name) return;
  reportedNames.set(thread, name);
  unreportedNames[thread] = name;
}

/*
 * The names noted since the last call, as {thread: name}, for a reply to the
 * host.
 */
function threadNames() {
  const names = unreportedNames;
  unreportedNames = {};
  return names;
}

/*
 * The RPC drain, for when the rings are not shared (see `transport`): read
 * one ring from `cursor`, stopping at a record not yet whole. `push` appends
 * one record to the reply. A torn read of a lapped slot is possible here and
 * not detected, as it was before shared memory; the host's reader in
 * `shared/ring.rs` is the one that guards against it.
 */
function drainRing(records, head, capacity, cursor, limit, push) {
  const written = head.readU64().toNumber();
  let dropped = 0;
  if (written - cursor > capacity) {
    dropped = written - cursor - capacity;
    cursor = written - capacity;
  }
  const end = Math.min(written, cursor + limit);
  let i = cursor;
  for (; i < end; i++) {
    const rec = records.add((i & (capacity - 1)) * REC_SIZE);
    if (rec.add(SEQ_OFFSET).readU32() !== ((i + 1) >>> 0)) break;
    push(rec);
  }
  return { cursor: i, dropped: dropped, pending: written - i };
}

function drainInstrumentation(limit) {
  const quads = [];
  const r = drainRing(irecords, ihead, icap, ireadCursor, limit, function (rec) {
    quads.push(rec.readU32(),
               rec.add(4).readU32(),
               rec.add(8).readU32(),
               rec.add(16).readU64().sub(t0).toNumber());
  });
  ireadCursor = r.cursor;
  return { quads: quads, dropped: r.dropped, pending: r.pending };
}

function drainStates(limit) {
  // Flat triples: [tsDelta, thread, state]. One array rather than an array of
  // objects -- the RPC boundary is JSON, and objects would multiply its cost
  // by the number of records.
  const flat = [];
  const r = drainRing(precords, phead, pcap, preadCursor, limit, function (rec) {
    flat.push(rec.add(16).readU64().sub(t0).toNumber(),
              rec.add(8).readU32(),
              rec.readU32());
  });
  preadCursor = r.cursor;
  return { flat: flat, dropped: r.dropped, pending: r.pending };
}

/*
 * Map the region the host created, by name. The one part of the agent that is
 * per platform.
 */
function openRegion(name, size) {
  switch (Process.platform) {
    case 'darwin':
    case 'linux': {
      // NOTE: shm_open is variadic on macOS, but its mode argument is only
      // read with O_CREAT. Opening an existing object passes none, so the
      // variadic calling convention never comes into it.
      const O_RDWR = 2;
      const MAP_SHARED = 1;
      const shmOpen = new SystemFunction(findGlobalExport('shm_open'), 'int', ['pointer', 'int']);
      const close = new NativeFunction(findGlobalExport('close'), 'int', ['int']);

      const fd = shmOpen(Memory.allocUtf8String(name), O_RDWR);
      if (fd.value < 0) throw new Error('shm_open ' + name + ': errno ' + fd.errno);
      try {
        return mapPages(size, MAP_SHARED, fd.value);
      } finally {
        close(fd.value);
      }
    }
    // TODO: Windows would open the host's mapping with OpenFileMappingW and
    // map it with MapViewOfFile; see `shared/mod.rs`.
    default:
      throw new Error('no shared memory on ' + Process.platform);
  }
}

/*
 * mmap `size` bytes, zero-filled. With no fd, memory of our own: the rings'
 * home when they are not shared.
 */
function mapPages(size, flags, fd) {
  const PROT_READ_WRITE = 3;
  const mmap = new SystemFunction(findGlobalExport('mmap'), 'pointer',
                                  ['pointer', 'size_t', 'int', 'int', 'int', 'int64']);
  const base = mmap(NULL, size, PROT_READ_WRITE, flags, fd, 0);
  if (base.value.equals(ptr(-1))) throw new Error('mmap: errno ' + base.errno);
  return base.value;
}

function writeHeader(header, capacity) {
  header.writeU32(RING_MAGIC);
  header.add(4).writeU32(RING_VERSION);
  header.add(8).writeU32(capacity);
  header.add(12).writeU32(REC_SIZE);
  header.add(HEAD_OFFSET).writeU64(0);
}

function checkHeader(header, capacity) {
  const found = [header.readU32(), header.add(4).readU32(),
                 header.add(8).readU32(), header.add(12).readU32()];
  const wanted = [RING_MAGIC, RING_VERSION, capacity, REC_SIZE];
  if (found.join() !== wanted.join()) {
    throw new Error('ring header ' + found.join() + ', expected ' + wanted.join());
  }
}

function setup(layout) {
  const iring = layout.rings[0];
  const pring = layout.rings[1];
  let base = null;
  let fallback = null;
  if (layout.name !== null) {
    try {
      base = openRegion(layout.name, layout.size);
      checkHeader(base.add(iring.offset), iring.capacity);
      checkHeader(base.add(pring.offset), pring.capacity);
      transport = 'shm';
    } catch (e) {
      // NOTE: a mapping that failed its header check is left mapped; it is
      // the host's memory, and a host that wrote a bad header has a bug.
      base = null;
      fallback = e.message;
    }
  } else {
    fallback = 'the host shared no memory';
  }
  if (base === null) {
    // NOTE: fresh pages are zero, so every seq starts at 0 and no slot reads
    // as whole before it is written.
    const MAP_PRIVATE_ANON = Process.platform === 'darwin' ? 0x1002 : 0x22;
    base = mapPages(layout.size, MAP_PRIVATE_ANON, -1);
    writeHeader(base.add(iring.offset), iring.capacity);
    writeHeader(base.add(pring.offset), pring.capacity);
    transport = 'rpc';
  }
  // NOTE: a shared region is never unmapped. Unmapping it under a probe
  // still in flight would crash the target, and it is gone when the target
  // exits.
  ihead = base.add(iring.offset + HEAD_OFFSET);
  irecords = base.add(iring.offset + HEADER_SIZE);
  icap = iring.capacity;
  phead = base.add(pring.offset + HEAD_OFFSET);
  precords = base.add(pring.offset + HEADER_SIZE);
  pcap = pring.capacity;

  denyList = Memory.alloc(MAX_DENY * 4);
  denyCount = Memory.alloc(4);
  denyCount.writeS32(0);
  pollerStop = Memory.alloc(4);
  pollerStop.writeS32(0);
  pollerRunning = Memory.alloc(4);
  pollerRunning.writeS32(0);
  intervalUs = Memory.alloc(4);
  intervalUs.writeS32(1000);

  // tcc resolves gum's symbols on its own but not libSystem's, so every
  // native entry point the probe and the poller use is handed to it here.
  const symbols = {
    irecords: irecords, ihead: ihead,
    precords: precords, phead: phead,
    deny_list: denyList, deny_count: denyCount,
    poller_stop: pollerStop, poller_running: pollerRunning,
    interval_us: intervalUs,
  };
  const missing = [];
  for (const name of NATIVE_SYMBOLS) {
    try {
      symbols[name] = findGlobalExport(name);
    } catch (e) {
      missing.push(name);
    }
  }
  if (missing.length > 0) {
    throw new Error('missing native symbols: ' + missing.join(', '));
  }

  natives = {
    mach_task_self: new NativeFunction(symbols.mach_task_self, 'uint', []),
    task_threads: new NativeFunction(symbols.task_threads, 'int', ['uint', 'pointer', 'pointer']),
    thread_info: new NativeFunction(symbols.thread_info, 'int', ['uint', 'int', 'pointer', 'pointer']),
    mach_port_deallocate: new NativeFunction(symbols.mach_port_deallocate, 'int', ['uint', 'uint']),
    vm_deallocate: new NativeFunction(symbols.vm_deallocate, 'int', ['uint', 'pointer', 'ulong']),
    clock: new NativeFunction(symbols.clock_gettime_nsec_np, 'uint64', ['int']),
  };

  cm = new CModule(cSource(icap, pcap), symbols);
  t0 = natives.clock(CLOCK_UPTIME_RAW);

  const main = Process.mainModule;
  return {
    engine: 'cmodule',
    // The host adds this to every delta it reads back, which is how agent
    // timestamps and host timestamps end up on one clock.
    t0: t0.toString(),
    clock: 'CLOCK_UPTIME_RAW',
    arch: Process.arch,
    pointerSize: Process.pointerSize,
    fridaVersion: Frida.version,
    transport: transport,
    fallback: fallback,
    mainModule: main === null ? null
      : { name: main.name, path: main.path || null,
          base: main.base.toString(), size: main.size },
  };
}

rpc.exports = {
  /*
   * `layout` is where the host put the rings: {name, size, rings: [{offset,
   * capacity}, {offset, capacity}]}, instrumentation then thread states. With
   * a name, the rings are in shared memory the host already initialised; with
   * none, or if the region cannot be opened, they are laid out the same way in
   * memory of our own and `drain` carries them across.
   */
  setup: function (layout) {
    // NOTE: an exception thrown out of an RPC export never reaches the host:
    // frida 0.17.2's binding cannot parse the error reply, and the call waits
    // for ever. So setup, which does the most that can fail, says so instead.
    try {
      return setup(layout);
    } catch (e) {
      return { error: e.stack || String(e) };
    }
  },

  modules: function () {
    return moduleList();
  },

  /*
   * Resolution ladder, kept for the addresses the host cannot resolve from
   * disk. M0's finding is why the symbol-table step is here and not optional:
   * an ordinary Rust function is a local symbol, so exports alone miss it.
   */
  resolve: function (name) {
    const tried = [];
    try {
      const p = findGlobalExport(name);
      if (p !== null && !p.isNull()) {
        return { address: p.toString(), how: 'global export' };
      }
    } catch (e) { tried.push('global export: ' + e.message); }

    const main = Process.mainModule;
    if (main !== null) {
      try {
        const p = main.findExportByName(name);
        if (p !== null && !p.isNull()) {
          return { address: p.toString(), how: 'main module export' };
        }
      } catch (e) { tried.push('main module export: ' + e.message); }
      try {
        const sym = main.enumerateSymbols().find(function (s) {
          return s.name === name || s.name === '_' + name;
        });
        if (sym !== undefined) {
          return { address: sym.address.toString(), how: 'main module symbol table' };
        }
      } catch (e) { tried.push('main module symbol table: ' + e.message); }
    }

    try {
      const p = DebugSymbol.getFunctionByName(name);
      if (p !== null && !p.isNull()) {
        return { address: p.toString(), how: 'DebugSymbol' };
      }
    } catch (e) { tried.push('DebugSymbol: ' + e.message); }

    return { address: null, how: null, tried: tried };
  },

  /*
   * Name addresses the host had no file to read.
   *
   * Some system dylibs exist on disk and some -- libc++.1.dylib, for one --
   * live only in the dyld shared cache, where the host has nothing to parse.
   * In-process, Frida can still walk their symbol tables, so this is the
   * fallback for exactly those.
   *
   * `DebugSymbol.fromAddress` is deliberately not used: measured against a
   * shared-cache address it returned a null name *and* a null module, so it
   * would have reported "no symbol" for code that is perfectly symbolicable.
   */
  symbolicate: function (addresses) {
    return addresses.map(function (a) {
      const p = ptr(a);
      const m = Process.findModuleByAddress(p);
      if (m === null) {
        return { address: a, name: null, module: null, symbolAddress: null };
      }
      const table = symbolTableFor(m);
      const hit = lookupSymbol(table, p);
      return {
        address: a,
        name: hit === null ? null : hit.name,
        module: m.name,
        symbolAddress: hit === null ? null : hit.address.toString(),
      };
    });
  },

  instrument: function (address, label) {
    const key = address;
    const existing = probes.get(key);
    if (existing !== undefined) {
      return { ok: true, index: existing.index, already: true };
    }
    const index = probeNames.length;
    probeNames.push(label);
    let listener;
    try {
      // The third argument is the per-listener data the C probe reads back as
      // its function index: this is how one CModule serves many functions.
      listener = Interceptor.attach(ptr(address), cm, ptr(index));
    } catch (e) {
      probeNames.pop();
      return { ok: false, error: e.message };
    }
    Interceptor.flush();
    probes.set(key, { listener: listener, index: index });
    return { ok: true, index: index };
  },

  uninstrument: function (index) {
    for (const [key, probe] of probes) {
      if (probe.index === index) {
        probe.listener.detach();
        Interceptor.flush();
        probes.delete(key);
        return { ok: true };
      }
    }
    return { ok: false, error: 'no probe with index ' + index };
  },

  startPolling: function (intervalMicros) {
    intervalUs.writeS32(Math.max(50, intervalMicros | 0));
    refreshDenyList();
    new NativeFunction(cm.flambe_start_poller, 'void', [])();
    return { ok: true, intervalUs: intervalUs.readS32(), denied: denyCount.readS32(),
             threadNames: threadNames() };
  },

  stopPolling: function () {
    if (cm === null) return { ok: true, alreadyStopped: true };
    new NativeFunction(cm.flambe_stop_poller, 'void', [])();
    // Wait for the poller thread to observe the flag and leave the CModule.
    // Unloading the script with that thread still inside it would tear the code
    // out from under a running thread.
    const deadline = Date.now() + 2000;
    while (pollerRunning.readS32() !== 0 && Date.now() < deadline) {
      Thread.sleep(0.002);
    }
    return { ok: true, stopped: pollerRunning.readS32() === 0 };
  },

  /*
   * With shared rings the host drains without calling us, so it calls this
   * now and then instead.
   */
  refreshDeny: function () {
    const denied = refreshDenyList();
    return { denied: denied, threadNames: threadNames() };
  },

  /*
   * The pull half of "pull, don't push", when the rings are not shared. `limit` bounds one drain so that a
   * target producing events faster than we can carry them across the RPC
   * boundary makes the host fall behind measurably -- as `pending` -- rather
   * than blocking it indefinitely.
   */
  drain: function (limit) {
    const cap = limit > 0 ? limit : 200000;
    refreshDenyList();
    const events = drainInstrumentation(cap);
    const states = drainStates(cap);
    return {
      names: probeNames,
      quads: events.quads,
      eventsDropped: events.dropped,
      eventsPending: events.pending,
      states: states.flat,
      statesDropped: states.dropped,
      statesPending: states.pending,
      threadNames: threadNames(),
    };
  },

  stats: function () {
    return {
      transport: transport,
      instrumentationWritten: ihead === null ? 0 : ihead.readU64().toNumber(),
      statesWritten: phead === null ? 0 : phead.readU64().toNumber(),
      polling: pollerRunning !== null && pollerRunning.readS32() !== 0,
      probes: probeNames.length,
      denied: denyCount === null ? 0 : denyCount.readS32(),
    };
  },
};
