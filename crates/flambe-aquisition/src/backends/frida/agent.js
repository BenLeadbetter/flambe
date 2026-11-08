// Flambé acquisition agent (M1).
//
// Loaded into the target by the Frida backend. It owns both halves of the
// event stream and puts them on one clock:
//
//   * instrumentation -- Interceptor probes whose body is compiled C, writing
//     entry/return records into a ring buffer;
//   * sampling        -- a native thread inside the target that suspends each
//     of the target's threads in turn, reads its register state and walks the
//     frame-pointer chain into a second ring buffer.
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

// Sample ring. Fixed-size slots rather than a packed stream: it costs memory,
// but detecting a wrap becomes an integer comparison instead of a parse, and a
// sampler that silently drops stacks is worse than one that admits it.
const SRING = 4096;
const MAX_FRAMES = 64;
const SREC_SIZE = 16 + MAX_FRAMES * 8;

// Threads the sampler must not touch: its own, and Frida's. See denyList().
const MAX_DENY = 64;

const probes = new Map();     // name/address key -> {listener, index}
const probeNames = [];        // index -> label, for the host's records

let cm = null;
let irecords = null;
let ihead = null;
let ireadCursor = 0;

let srecords = null;
let shead = null;
let sreadCursor = 0;

let denyList = null;
let denyCount = null;
let samplerStop = null;
let samplerRunning = null;
let intervalUs = null;

let t0 = null;
let natives = {};
let samplerThreadHandle = null;

const SOURCE = `
#include <gum/guminterceptor.h>

#define ICAPACITY ${IRING}
#define IMASK (ICAPACITY - 1)
#define SCAPACITY ${SRING}
#define SMASK (SCAPACITY - 1)
#define MAX_FRAMES ${MAX_FRAMES}
#define MAX_DENY ${MAX_DENY}
#define CLOCK_UPTIME_RAW ${CLOCK_UPTIME_RAW}

/* <mach/arm/thread_status.h> */
#define ARM_THREAD_STATE64 6
#define ARM_THREAD_STATE64_COUNT 68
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
  guint16 state;     /* TH_STATE_* */
  guint8 depth;
  guint8 flags;      /* bit 0: stack hit MAX_FRAMES and was truncated */
  guint64 frames[MAX_FRAMES];  /* leaf first */
} SRec;

typedef struct {
  guint64 x[29];
  guint64 fp;
  guint64 lr;
  guint64 sp;
  guint64 pc;
  guint32 cpsr;
  guint32 pad;
} ArmState;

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
extern SRec srecords[];
extern gint shead;
extern guint32 deny_list[];
extern gint deny_count;
extern gint sampler_stop;
extern gint sampler_running;
extern gint interval_us;

extern guint64 clock_gettime_nsec_np (int clock_id);
extern guint mach_task_self (void);
extern guint mach_thread_self (void);
extern int task_threads (guint task, guint ** list, guint * count);
extern int thread_suspend (guint thread);
extern int thread_resume (guint thread);
extern int thread_get_state (guint thread, int flavor, void * state, guint * count);
extern int thread_info (guint thread, int flavor, void * info, guint * count);
extern int mach_port_deallocate (guint task, guint name);
extern int vm_deallocate (guint task, gpointer address, gsize size);
extern gpointer pthread_from_mach_thread_np (guint thread);
extern gpointer pthread_get_stackaddr_np (gpointer thread);
extern gsize pthread_get_stacksize_np (gpointer thread);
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

/* ----------------------------------------------------------------- sampler */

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
 * Unwind one suspended thread by walking the frame-pointer chain.
 *
 * Apple's arm64 ABI requires x29 to hold a valid frame pointer at every call
 * boundary, which is what makes this legitimate rather than a heuristic --
 * unlike a stack scan, every frame here is one the ABI says is there. The
 * cost is that a frame built by hand-written assembly or a JIT that does not
 * honour the ABI ends the walk.
 *
 * Everything is bounded by the thread's own stack, obtained from pthread, so
 * a corrupt chain terminates the walk rather than faulting the target.
 */
static void
sample_thread (guint thread, guint64 ts)
{
  ArmState state;
  BasicInfo info;
  guint state_count = ARM_THREAD_STATE64_COUNT;
  guint info_count = THREAD_BASIC_INFO_COUNT;
  gpointer pt;
  guint64 lo, hi, fp, previous_fp;
  gint slot;
  SRec * r;
  guint8 depth = 0;
  gboolean lr_pushed = FALSE;

  pt = pthread_from_mach_thread_np (thread);
  if (pt == NULL)
    return;
  hi = (guint64) pthread_get_stackaddr_np (pt);
  lo = hi - (guint64) pthread_get_stacksize_np (pt);
  if (hi <= lo)
    return;

  /*
   * NOTE: the run state is read *before* suspending. Once we have suspended
   * the thread it reports TH_STATE_WAITING -- it is waiting on us -- so a
   * spinning thread would look idle.
   */
  if (thread_info (thread, THREAD_BASIC_INFO, &info, &info_count) != 0)
    info.run_state = 0;

  if (thread_suspend (thread) != 0)
    return;

  if (thread_get_state (thread, ARM_THREAD_STATE64, &state, &state_count) != 0)
  {
    thread_resume (thread);
    return;
  }

  slot = g_atomic_int_add (&shead, 1);
  r = &srecords[slot & SMASK];
  r->ts = ts;
  r->thread = thread;
  r->state = (guint16) info.run_state;
  r->flags = 0;

  r->frames[depth++] = state.pc;
  if (state.lr != 0 && state.lr != state.pc)
  {
    r->frames[depth++] = state.lr;
    lr_pushed = TRUE;
  }

  fp = state.fp;
  previous_fp = state.sp;
  while (depth < MAX_FRAMES)
  {
    guint64 next, ret;

    /* Monotonic, aligned, and inside this thread's own stack, or we stop. */
    if (fp <= previous_fp || fp < lo || fp + 16 > hi || (fp & 15) != 0)
      break;

    next = *((guint64 *) (gsize) fp);
    ret = *((guint64 *) (gsize) (fp + 8));
    if (ret == 0)
      break;

    /*
     * When the sampled function has already established its frame, the return
     * address is in both LR and the frame -- push it once. Only the first
     * walked frame can collide this way, so genuine direct recursion (where
     * consecutive frames legitimately share a return address) survives.
     */
    if (!(lr_pushed && depth == 2 && ret == state.lr))
      r->frames[depth++] = ret;

    previous_fp = fp;
    fp = next;
  }
  if (depth == MAX_FRAMES)
    r->flags |= 1;
  r->depth = depth;

  thread_resume (thread);
}

static gpointer
sampler_main (gpointer data)
{
  guint task = mach_task_self ();
  guint self = mach_thread_self ();
  guint64 next_tick = clock_gettime_nsec_np (CLOCK_UPTIME_RAW);

  (void) data;

  while (flag_get (&sampler_stop) == 0)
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
          sample_thread (thread, ts);
        mach_port_deallocate (task, thread);
      }
      vm_deallocate (task, threads, count * sizeof (guint));
    }

    /*
     * Pace against an absolute deadline, not "sleep N after each pass", so the
     * sample rate does not drift with how long a pass took. If we have fallen
     * behind, reset the deadline instead of bursting to catch up: a burst
     * would suspend every thread repeatedly in a tight loop.
     */
    next_tick += (guint64) flag_get (&interval_us) * 1000;
    now = clock_gettime_nsec_np (CLOCK_UPTIME_RAW);
    if (next_tick > now)
      usleep ((guint) ((next_tick - now) / 1000));
    else
      next_tick = now;
  }

  flag_set (&sampler_running, 0);
  return NULL;
}

void
flambe_start_sampler (void)
{
  gpointer thread;

  if (flag_get (&sampler_running) != 0)
    return;
  flag_set (&sampler_stop, 0);
  flag_set (&sampler_running, 1);
  if (pthread_create (&thread, NULL, sampler_main, NULL) != 0)
    flag_set (&sampler_running, 0);
}

void
flambe_stop_sampler (void)
{
  flag_set (&sampler_stop, 1);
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
  'thread_suspend', 'thread_resume', 'thread_get_state', 'thread_info',
  'mach_port_deallocate', 'vm_deallocate', 'pthread_from_mach_thread_np',
  'pthread_get_stackaddr_np', 'pthread_get_stacksize_np', 'pthread_create',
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
 * Which Mach threads must the sampler leave alone?
 *
 * `Process.enumerateThreads()` reports the target's threads and hides Frida's
 * own; `task_threads()` in the C sampler sees everything. The difference is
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

function drainSamples(limit) {
  const written = shead.readS32() >>> 0;
  let dropped = 0;
  if (written - sreadCursor > SRING) {
    dropped = written - sreadCursor - SRING;
    sreadCursor = written - SRING;
  }
  const end = Math.min(written, sreadCursor + limit);
  // Flat, self-describing: [tsDelta, thread, state, flags, depth, ...frames].
  // One array rather than an array of objects -- the RPC boundary is JSON, and
  // objects would multiply its cost by the number of samples.
  const flat = [];
  for (let i = sreadCursor; i < end; i++) {
    const rec = srecords.add((i & (SRING - 1)) * SREC_SIZE);
    const depth = rec.add(14).readU8();
    flat.push(rec.readU64().sub(t0).toNumber(),
              rec.add(8).readU32(),
              rec.add(12).readU16(),
              rec.add(15).readU8(),
              depth);
    for (let f = 0; f < depth; f++) {
      flat.push(rec.add(16 + f * 8).readU64().toNumber());
    }
  }
  sreadCursor = end;
  return { flat: flat, dropped: dropped, pending: written - end };
}

rpc.exports = {
  setup: function () {
    irecords = Memory.alloc(IRING * IREC_SIZE);
    ihead = Memory.alloc(4);
    ihead.writeU32(0);
    srecords = Memory.alloc(SRING * SREC_SIZE);
    shead = Memory.alloc(4);
    shead.writeU32(0);
    denyList = Memory.alloc(MAX_DENY * 4);
    denyCount = Memory.alloc(4);
    denyCount.writeS32(0);
    samplerStop = Memory.alloc(4);
    samplerStop.writeS32(0);
    samplerRunning = Memory.alloc(4);
    samplerRunning.writeS32(0);
    intervalUs = Memory.alloc(4);
    intervalUs.writeS32(1000);

    // tcc resolves gum's symbols on its own but not libSystem's, so every
    // native entry point the probe and the sampler use is handed to it here.
    const symbols = {
      irecords: irecords, ihead: ihead,
      srecords: srecords, shead: shead,
      deny_list: denyList, deny_count: denyCount,
      sampler_stop: samplerStop, sampler_running: samplerRunning,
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
      sampleCapacity: SRING,
      maxFrames: MAX_FRAMES,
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

  startSampling: function (intervalMicros) {
    intervalUs.writeS32(Math.max(50, intervalMicros | 0));
    refreshDenyList();
    samplerThreadHandle = new NativeFunction(cm.flambe_start_sampler, 'void', []);
    samplerThreadHandle();
    return { ok: true, intervalUs: intervalUs.readS32(), denied: denyCount.readS32() };
  },

  stopSampling: function () {
    if (cm === null) return { ok: true, alreadyStopped: true };
    new NativeFunction(cm.flambe_stop_sampler, 'void', [])();
    // Wait for the sampler thread to observe the flag and leave the CModule.
    // Unloading the script with that thread still inside it would tear the code
    // out from under a running thread.
    const deadline = Date.now() + 2000;
    while (samplerRunning.readS32() !== 0 && Date.now() < deadline) {
      Thread.sleep(0.002);
    }
    return { ok: true, stopped: samplerRunning.readS32() === 0 };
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
    const samples = drainSamples(cap);
    return {
      names: probeNames,
      quads: events.quads,
      eventsDropped: events.dropped,
      eventsPending: events.pending,
      samples: samples.flat,
      samplesDropped: samples.dropped,
      samplesPending: samples.pending,
    };
  },

  stats: function () {
    return {
      instrumentationWritten: ihead === null ? 0 : ihead.readS32() >>> 0,
      samplesWritten: shead === null ? 0 : shead.readS32() >>> 0,
      sampling: samplerRunning !== null && samplerRunning.readS32() !== 0,
      probes: probeNames.length,
      denied: denyCount === null ? 0 : denyCount.readS32(),
    };
  },
};
