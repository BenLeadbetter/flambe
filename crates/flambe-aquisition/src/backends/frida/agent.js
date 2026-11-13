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
//     instrumented calls only (PLAN.md, the 2026-11-13 direction change), so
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

// Instrumentation ring. 2^18 records x 24 bytes = 6 MiB. At the ~59k calls/s
// per function that M0 says is the 1%-overhead budget, this holds about a
// second of a dozen instrumented functions -- far more than the ~33 ms between
// drains, so the buffer only wraps if the host has stalled.
const IRING = 1 << 18;
const IREC_SIZE = 24;

// Thread-state ring. 2^14 records x 16 bytes = 256 KiB: at 1 kHz over a dozen
// threads, over a second between drains. Fixed-size slots, so a wrap is an
// integer comparison and is reported as dropped rather than hidden.
const STATE_RING = 1 << 14;
const STATE_REC_SIZE = 16;

// Threads the poller must not report: its own, and Frida's. See denyList().
const MAX_DENY = 64;

const probes = new Map();     // name/address key -> {listener, index}
const probeNames = [];        // index -> label, for the host's records

let cm = null;
let irecords = null;
let ihead = null;
let ireadCursor = 0;

let precords = null;
let phead = null;
let preadCursor = 0;

let denyList = null;
let denyCount = null;
let pollerStop = null;
let pollerRunning = null;
let intervalUs = null;

let t0 = null;
let natives = {};

const SOURCE = `
#include <gum/guminterceptor.h>

#define ICAPACITY ${IRING}
#define IMASK (ICAPACITY - 1)
#define PCAPACITY ${STATE_RING}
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
  guint32 pad;
  guint64 ts;        /* CLOCK_UPTIME_RAW nanoseconds */
} IRec;

typedef struct {
  guint64 ts;
  guint32 thread;
  guint32 state;     /* TH_STATE_*, or 0 when thread_info failed */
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
extern gint ihead;
extern PRec precords[];
extern gint phead;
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

/* ------------------------------------------------------------------ probes */

static void
push_event (guint32 kind, GumInvocationContext * ic)
{
  gint slot = g_atomic_int_add (&ihead, 1);
  IRec * r = &irecords[slot & IMASK];
  r->kind = kind;
  r->index = GPOINTER_TO_UINT (gum_invocation_context_get_listener_function_data (ic));
  r->thread = gum_invocation_context_get_thread_id (ic);
  r->ts = clock_gettime_nsec_np (CLOCK_UPTIME_RAW);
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
  gint slot;
  PRec * r;

  if (thread_info (thread, THREAD_BASIC_INFO, &info, &info_count) != 0)
    info.run_state = 0;

  slot = g_atomic_int_add (&phead, 1);
  r = &precords[slot & PMASK];
  r->ts = ts;
  r->thread = thread;
  r->state = (guint32) info.run_state;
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
 * whenever the host drains. Recomputing matters: if Frida grows its pool
 * mid-session, those threads would otherwise start appearing in the profile as
 * threads of the program under test.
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

  // Release the send rights task_threads just handed us, and the array itself.
  for (const id of all) natives.mach_port_deallocate(task, id);
  natives.vm_deallocate(task, array, count * 4);

  const n = Math.min(denied.length, MAX_DENY);
  for (let i = 0; i < n; i++) denyList.add(i * 4).writeU32(denied[i]);
  denyCount.writeS32(n);
  return n;
}

function drainInstrumentation(limit) {
  const written = ihead.readS32() >>> 0;
  let dropped = 0;
  if (written - ireadCursor > IRING) {
    dropped = written - ireadCursor - IRING;
    ireadCursor = written - IRING;
  }
  const end = Math.min(written, ireadCursor + limit);
  const quads = [];
  for (let i = ireadCursor; i < end; i++) {
    const rec = irecords.add((i & (IRING - 1)) * IREC_SIZE);
    quads.push(rec.readU32(),
               rec.add(4).readU32(),
               rec.add(8).readU32(),
               rec.add(16).readU64().sub(t0).toNumber());
  }
  ireadCursor = end;
  return { quads: quads, dropped: dropped, pending: written - end };
}

function drainStates(limit) {
  const written = phead.readS32() >>> 0;
  let dropped = 0;
  if (written - preadCursor > STATE_RING) {
    dropped = written - preadCursor - STATE_RING;
    preadCursor = written - STATE_RING;
  }
  const end = Math.min(written, preadCursor + limit);
  // Flat triples: [tsDelta, thread, state]. One array rather than an array of
  // objects -- the RPC boundary is JSON, and objects would multiply its cost
  // by the number of records.
  const flat = [];
  for (let i = preadCursor; i < end; i++) {
    const rec = precords.add((i & (STATE_RING - 1)) * STATE_REC_SIZE);
    flat.push(rec.readU64().sub(t0).toNumber(),
              rec.add(8).readU32(),
              rec.add(12).readU32());
  }
  preadCursor = end;
  return { flat: flat, dropped: dropped, pending: written - end };
}

rpc.exports = {
  setup: function () {
    irecords = Memory.alloc(IRING * IREC_SIZE);
    ihead = Memory.alloc(4);
    ihead.writeU32(0);
    precords = Memory.alloc(STATE_RING * STATE_REC_SIZE);
    phead = Memory.alloc(4);
    phead.writeU32(0);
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
      mach_port_deallocate: new NativeFunction(symbols.mach_port_deallocate, 'int', ['uint', 'uint']),
      vm_deallocate: new NativeFunction(symbols.vm_deallocate, 'int', ['uint', 'pointer', 'ulong']),
      clock: new NativeFunction(symbols.clock_gettime_nsec_np, 'uint64', ['int']),
    };

    cm = new CModule(SOURCE, symbols);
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
      instrumentationCapacity: IRING,
      stateCapacity: STATE_RING,
      mainModule: main === null ? null
        : { name: main.name, path: main.path || null,
            base: main.base.toString(), size: main.size },
    };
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
    return { ok: true, intervalUs: intervalUs.readS32(), denied: denyCount.readS32() };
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
   * The pull half of "pull, don't push". `limit` bounds one drain so that a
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
    };
  },

  stats: function () {
    return {
      instrumentationWritten: ihead === null ? 0 : ihead.readS32() >>> 0,
      statesWritten: phead === null ? 0 : phead.readS32() >>> 0,
      polling: pollerRunning !== null && pollerRunning.readS32() !== 0,
      probes: probeNames.length,
      denied: denyCount === null ? 0 : denyCount.readS32(),
    };
  },
};
