// Flambé acquisition agent (M1).
//
// Loaded into the target by the Frida backend. It owns both halves of the
// event stream and puts them on one clock:
//
//   * instrumentation -- Interceptor probes whose body is compiled C, writing
//     entry/return records into a ring buffer, and at each entry the stack the
//     call was made from into a third (see take_stack());
//   * thread states   -- a native thread inside the target that polls each of
//     the target's threads for its run state into a second ring buffer. It
//     never suspends a thread and never walks a stack: the views draw
//     instrumented calls only (docs/design.md, the 2026-11-13 direction change), so
//     the thread lanes are all this half feeds.
//
// Changing a probe is the one time the agent suspends the target's threads:
// briefly, to hold them clear of the code being patched (issue #32, see
// whileQuiesced()).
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

// The three rings -- instrumentation events, thread states and stacks -- are
// laid out by the host (`shared/ring.rs` is the contract) in memory it shares
// with us, and read by the host where they lie: no event crosses the RPC
// boundary. `setup` is told where they are. Each is a 64-byte header, then
// fixed 24-byte records:
//
//   header  0 magic u32   4 version u32   8 capacity u32   12 record_size u32
//          16 head u64 (atomic: slots ever reserved)
//          24 epoch u32 (bumped by the reader when it loses records)
//   record  0 tag u32   4 value u32   8 thread u32   12 seq u32   16 ts u64
//
// A writer reserves slot n by bumping `head`, fills the record in, and only
// then stores seq = n + 1. That last store is what tells the reader the
// record is whole. Fixed-size slots, so a wrap is an integer comparison and is
// reported as dropped rather than hidden.
const RING_MAGIC = 0x42524c46;  // "FLRB", little-endian
const RING_VERSION = 2;
const HEADER_SIZE = 64;
const HEAD_OFFSET = 16;
const EPOCH_OFFSET = 24;
const REC_SIZE = 24;
const SEQ_OFFSET = 12;

// Threads the poller must not report: its own, and Frida's. See denyList().
const MAX_DENY = 64;

// How many of the target's threads changing a probe can hold still. See
// whileQuiesced().
const MAX_HELD = 1024;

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

let srecords = null;
let shead = null;
let sepoch = null;
let scap = 0;
let sreadCursor = 0;

let denyList = null;
let denyCount = null;
let pollerStop = null;
let pollerRunning = null;
let pollerThread = null;
let intervalUs = null;
let held = null;
let letGo = null;

// Thread names as last reported to the host, so each is sent once and again
// only if it changes. See threadNames().
const reportedNames = new Map();  // Mach thread port -> name
let unreportedNames = {};

// The stack walk in use: 'generated' or 'compiled', and why not the generated
// one if not. See chooseWalk().
let walk = null;
let walkFallback = null;
// Kept here so that the code and the flag outlive setup(): Frida frees what
// Memory.alloc gave once nothing refers to it.
let walkCode = null;
let walkOn = null;

let t0 = null;
let natives = {};

/*
 * The probe's C source: probe.c, with the parameters it leaves to the agent
 * defined ahead of it.
 *
 * NOTE: PROBE_C is not defined here. The host appends its definition to this
 * script, from probe.c (agent_script() in mod.rs); it comes last so that
 * 'use strict' stays the script's first statement.
 */
function probeSource(icapacity, pcapacity, scapacity, maxFrames) {
  const params = {
    ICAPACITY: icapacity,
    PCAPACITY: pcapacity,
    SCAPACITY: scapacity,
    MAX_DENY,
    CLOCK_UPTIME_RAW,
    MAX_HELD,
    MAX_FRAMES: maxFrames,
  };
  const defines = Object.entries(params).map(([name, value]) => `#define ${name} ${value}\n`);
  return defines.join('') + PROBE_C;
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
  'usleep', 'thread_suspend', 'thread_resume', 'thread_get_state',
  'pthread_key_create', 'pthread_key_delete', 'pthread_getspecific',
  'pthread_setspecific', 'pthread_self', 'pthread_get_stackaddr_np',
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
 * Stop the poller and wait for its thread to leave the CModule, which
 * unloading the script would otherwise tear out from under it. Says whether it
 * stopped.
 */
function stopPoller() {
  new NativeFunction(cm.flambe_stop_poller, 'void', [])();
  const deadline = Date.now() + 2000;
  while (pollerRunning.readS32() !== 0 && Date.now() < deadline) {
    Thread.sleep(0.002);
  }
  return pollerRunning.readS32() === 0;
}

/*
 * Run `action`, which attaches or detaches probes and flushes, with the
 * target's threads held where that is safe (issue #32, and flambe_quiesce() in
 * the C source). `prologues` are the addresses of the functions it patches.
 *
 * NOTE: the module list is read before any thread is held: enumerating takes
 * dyld's lock, which a held thread could own.
 */
function whileQuiesced(prologues, action) {
  const modules = Process.enumerateModules()
    .map(function (m) { return [m.base, m.base.add(m.size)]; })
    .sort(function (a, b) { return a[0].compare(b[0]); });
  const ranges = Memory.alloc(Math.max(1, modules.length) * 16);
  modules.forEach(function (m, i) {
    ranges.add(i * 16).writeU64(uint64(m[0].toString()));
    ranges.add(i * 16 + 8).writeU64(uint64(m[1].toString()));
  });
  const starts = Memory.alloc(Math.max(1, prologues.length) * 8);
  prologues.forEach(function (p, i) {
    starts.add(i * 8).writeU64(uint64(ptr(p).toString()));
  });

  refreshDenyList();
  const n = natives.quiesce(ranges, modules.length, starts, prologues.length,
                            held, MAX_HELD);
  if (n < 0) {
    throw new Error('the target\'s threads did not settle somewhere safe to change a probe');
  }
  try {
    return action();
  } finally {
    natives.resume(held, n);
  }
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

function drainStacks(limit) {
  // Flat quads of the records as they lie: [tag, value, thread, ts]. A stack
  // record's ts is an id or an address, below 2^47, so a double holds it.
  const flat = [];
  const r = drainRing(srecords, shead, scap, sreadCursor, limit, function (rec) {
    flat.push(rec.readU32(),
              rec.add(4).readU32(),
              rec.add(8).readU32(),
              rec.add(16).readU64().toNumber());
  });
  sreadCursor = r.cursor;
  // NOTE: what the host's reader does with shared rings: the probes send
  // again what they sent before a loss. See take_stack().
  if (r.dropped > 0) sepoch.writeU32(sepoch.readU32() + 1);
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
  header.add(EPOCH_OFFSET).writeU32(0);
}

function checkHeader(header, capacity) {
  const found = [header.readU32(), header.add(4).readU32(),
                 header.add(8).readU32(), header.add(12).readU32()];
  const wanted = [RING_MAGIC, RING_VERSION, capacity, REC_SIZE];
  if (found.join() !== wanted.join()) {
    throw new Error('ring header ' + found.join() + ', expected ' + wanted.join());
  }
}

/*
 * The stack walk, flambe_walk_c() in probe.c, as arm64 machine code.
 *
 * tcc does not optimise: it keeps every local in memory, so the C walk costs
 * ~5.5 ns a frame where an optimising compiler's costs ~1 (issue #35). This
 * is the loop an optimising compiler would make, written with Frida's own code
 * writer, so there is no compiler to find and nothing to ship. Another
 * architecture needs only this function again, with its own writer.
 *
 * NOTE: it must do exactly what flambe_walk_c() does, frame for frame and
 * bit for bit of the hash: checkWalk() holds it to that before it is used.
 *
 * FIXME: CModule's `toolchain: 'external'` would compile the whole probe with
 * the system clang at -O2, and so make this unnecessary, but from a host built
 * on frida-core-devkit (as the frida crate is) it never runs clang:
 * https://github.com/frida/frida/issues/3820. Once that is fixed, measure it
 * against this walk (issue #35).
 *
 * Arguments as flambe_walk_c()'s, in x0-x6: lr, fp, sp, top, stop_fp, frames,
 * hash. Returns the frame count in w0. Uses only x0-x16, which a callee may
 * clobber, and no stack.
 */
function emitWalk(maxFrames) {
  const code = Memory.alloc(Process.pageSize);
  Memory.patchCode(code, Process.pageSize, function (c) {
    const w = new Arm64Writer(c, { pc: code });
    // The arithmetic, encoded by hand: the writer does not have all of it.
    // Registers by number. >>> 0 keeps each word unsigned.
    // NOTE: each encoding was checked against clang's assembler, and
    // checkWalk() is what catches one that is wrong: a bad tst once passed
    // every case but "misaligned".
    const and = (d, n, m) => w.putInstruction((0x8a000000 | (m << 16) | (n << 5) | d) >>> 0);
    const eor = (d, n, m) => w.putInstruction((0xca000000 | (m << 16) | (n << 5) | d) >>> 0);
    // madd xd, xn, xm, xzr
    const mul = (d, n, m) => w.putInstruction((0x9b007c00 | (m << 16) | (n << 5) | d) >>> 0);
    // ubfm xd, xn, #shift, #63
    const lsr = (d, n, shift) => w.putInstruction((0xd340fc00 | (shift << 16) | (n << 5) | d) >>> 0);
    // ands xzr, xn, #7
    const tstLow3 = n => w.putInstruction((0xf240081f | (n << 5)) >>> 0);
    // MIX: h ^= v; h *= K; h ^= h >> 29. h in x7, K in x11.
    const mix = function (v) {
      eor(7, 7, v);
      mul(7, 7, 11);
      lsr(16, 7, 29);
      eor(7, 7, 16);
    };

    w.putLdrRegRegOffset('x7', 'x6', 0);             // h = *hash
    w.putMovRegReg('x8', 'x2');                       // floor = sp
    w.putLdrRegU64('x10', 1);                         // n = 1
    w.putLdrRegU64('x11', uint64('0x9E3779B97F4A7C15'));
    w.putLdrRegU64('x12', uint64('0x00007fffffffffff')); // PC_MASK
    w.putLdrRegU64('x15', maxFrames);

    and(13, 0, 12);                                   // frames[0] = lr & PC_MASK
    w.putStrRegRegOffset('x13', 'x5', 0);
    w.putAddRegRegImm('x5', 'x5', 8);
    mix(13);

    // f is x1. Each check ends the walk as flambe_walk_c()'s loop condition does.
    w.putLabel('loop');
    tstLow3(1);                                       // (f & 7) == 0
    w.putBCondLabel('ne', 'done');
    w.putCmpRegReg('x1', 'x8');                       // f >= floor
    w.putBCondLabel('lo', 'done');
    w.putAddRegRegImm('x13', 'x1', 16);               // f + 16 <= top
    w.putCmpRegReg('x13', 'x3');
    w.putBCondLabel('hi', 'done');
    w.putCmpRegReg('x10', 'x15');                     // n != MAX_FRAMES
    w.putBCondLabel('eq', 'done');

    w.putLdrRegRegOffset('x13', 'x1', 0);             // next = record[0]
    w.putCbzRegLabel('x4', 'no_stop');                // stop_fp != 0 &&
    w.putCmpRegReg('x13', 'x4');                      //   next == stop_fp
    w.putBCondLabel('eq', 'done');
    w.putLabel('no_stop');
    w.putLdrRegRegOffset('x14', 'x1', 8);             // record[1] == 0
    w.putCbzRegLabel('x14', 'done');

    and(14, 14, 12);                                  // frames[n] = record[1] & PC_MASK
    w.putStrRegRegOffset('x14', 'x5', 0);
    w.putAddRegRegImm('x5', 'x5', 8);
    mix(14);
    w.putAddRegRegImm('x10', 'x10', 1);               // n++
    w.putAddRegRegImm('x8', 'x1', 16);                // floor = f + 16
    w.putMovRegReg('x1', 'x13');                      // f = next
    w.putBLabel('loop');

    w.putLabel('done');
    w.putStrRegRegOffset('x7', 'x6', 0);              // *hash = h
    w.putMovRegReg('x0', 'x10');
    w.putRet();
    w.flush();
  });
  return code;
}

/*
 * Frame chains to hold the generated walk to the C one with, one for each way
 * a walk can end. Each is {fp, sp, top, stop, lr} over records laid out in
 * `memory`, like a stack: record i at memory + 16 i, its saved fp the next
 * record's address and its return address with signature bits above the
 * address, which the walk must mask off.
 */
function walkCases(maxFrames) {
  const count = maxFrames + 8;
  const memory = Memory.alloc(16 * (count + 1));
  const record = i => memory.add(16 * i);
  const lr = ptr('0xa5a5000000001000');
  const build = function (edit) {
    for (let i = 0; i !== count; i++) {
      record(i).writePointer(record(i + 1));
      record(i).add(8).writePointer(lr.add(4 * (i + 1)));
    }
    record(count - 1).add(8).writePointer(ptr(0));
    edit();
  };
  const top = record(count + 1);
  const whole = { fp: record(0), sp: record(0), top: top, stop: ptr(0), lr: lr };
  return [
    // Every frame up to MAX_FRAMES, and no further.
    ['too deep', () => {}, whole],
    // The thread's outermost frame, which returns to nothing.
    ['outermost', () => record(5).add(8).writePointer(ptr(0)), whole],
    // At the enclosing instrumented call.
    ['stop', () => {}, Object.assign({}, whole, { stop: record(4) })],
    // A saved fp of 0 is not a stop when there is no stop_fp.
    ['null fp, no stop', () => record(3).writePointer(ptr(0)), whole],
    ['misaligned', () => record(3).writePointer(record(4).add(4)), whole],
    ['downwards', () => record(3).writePointer(record(1)), whole],
    ['past the top', () => {}, Object.assign({}, whole, { top: record(6).add(8) })],
    ['below sp', () => {}, Object.assign({}, whole, { sp: record(1) })],
    ['no records', () => {}, Object.assign({}, whole, { fp: ptr(0) })],
  ].map(([name, edit, args]) => ({ name: name, build: () => build(edit), args: args, memory: memory }));
}

/*
 * Why the generated walk does not do what the C one does on every case of
 * walkCases(), or null if it does: the same frames, and the same hash.
 */
function checkWalk(generated, compiled, maxFrames) {
  const types = ['uint', ['pointer', 'pointer', 'pointer', 'pointer', 'pointer', 'pointer', 'pointer']];
  const walks = [
    new NativeFunction(generated.sign(), types[0], types[1]),
    new NativeFunction(compiled, types[0], types[1]),
  ];
  for (const c of walkCases(maxFrames)) {
    const results = walks.map(function (walkFn) {
      c.build();
      const frames = Memory.alloc(8 * maxFrames);
      const hash = Memory.alloc(8);
      hash.writeU64(uint64('0x0123456789abcdef'));
      const a = c.args;
      const n = walkFn(a.lr, a.fp, a.sp, a.top, a.stop, frames, hash);
      const out = [];
      for (let i = 0; i !== Math.min(n, maxFrames); i++) out.push(frames.add(8 * i).readU64().toString(16));
      return { n: n, frames: out.join(','), hash: hash.readU64().toString(16) };
    });
    const [g, c2] = results;
    if (g.n !== c2.n || g.frames !== c2.frames || g.hash !== c2.hash) {
      return `on "${c.name}" it gave ${g.n} frames, hash ${g.hash}, and the C walk ${c2.n}, hash ${c2.hash}`;
    }
  }
  return null;
}

/*
 * Turn the generated walk on if it may be and if it does what the C one does,
 * and set `walk` and `walkFallback` to say which is in use.
 */
function chooseWalk(wanted, maxFrames, emitError) {
  if (wanted === 'compiled') {
    walk = 'compiled';
    walkFallback = 'the host asked for it';
    return;
  }
  if (walkCode === null) {
    walk = 'compiled';
    walkFallback = emitError !== null
      ? 'the generated walk could not be written: ' + emitError
      : `there is no generated walk for ${Process.arch}`;
    return;
  }
  let reason;
  try {
    reason = checkWalk(walkCode, cm.flambe_walk_c, maxFrames);
  } catch (e) {
    reason = 'its check failed: ' + e.message;
  }
  if (reason !== null) {
    walk = 'compiled';
    walkFallback = 'the generated walk is wrong ' + reason;
    return;
  }
  walkOn.writeS32(1);
  walk = 'generated';
  walkFallback = null;
}

function setup(layout) {
  const iring = layout.rings[0];
  const pring = layout.rings[1];
  const sring = layout.rings[2];
  let base = null;
  let fallback = null;
  if (layout.name !== null) {
    try {
      base = openRegion(layout.name, layout.size);
      checkHeader(base.add(iring.offset), iring.capacity);
      checkHeader(base.add(pring.offset), pring.capacity);
      checkHeader(base.add(sring.offset), sring.capacity);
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
    writeHeader(base.add(sring.offset), sring.capacity);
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
  shead = base.add(sring.offset + HEAD_OFFSET);
  sepoch = base.add(sring.offset + EPOCH_OFFSET);
  srecords = base.add(sring.offset + HEADER_SIZE);
  scap = sring.capacity;

  denyList = Memory.alloc(MAX_DENY * 4);
  denyCount = Memory.alloc(4);
  denyCount.writeS32(0);
  pollerStop = Memory.alloc(4);
  pollerStop.writeS32(0);
  pollerRunning = Memory.alloc(4);
  pollerRunning.writeS32(0);
  pollerThread = Memory.alloc(4);
  pollerThread.writeS32(0);
  held = Memory.alloc(MAX_HELD * 4);
  letGo = Memory.alloc(MAX_HELD * 4);
  intervalUs = Memory.alloc(4);
  intervalUs.writeS32(1000);
  const nextStackId = Memory.alloc(4);
  nextStackId.writeS32(0);
  walkOn = Memory.alloc(4);
  walkOn.writeS32(0);
  // NOTE: the probe calls walk_generated only once walkOn is set, so where
  // there is none, any address links it: this one is never called.
  walkCode = null;
  let walkEmitError = null;
  if (Process.arch === 'arm64') {
    try {
      walkCode = emitWalk(layout.maxFrames);
    } catch (e) {
      walkEmitError = e.message;
    }
  }
  const tlsKey = Memory.alloc(8);

  // tcc resolves gum's symbols on its own but not libSystem's, so every
  // native entry point the probe and the poller use is handed to it here.
  const symbols = {
    irecords: irecords, ihead: ihead,
    precords: precords, phead: phead,
    deny_list: denyList, deny_count: denyCount,
    poller_stop: pollerStop, poller_running: pollerRunning,
    poller_thread: pollerThread, let_go: letGo,
    interval_us: intervalUs,
    srecords: srecords, shead: shead, stacks_epoch: sepoch,
    next_stack_id: nextStackId, tls_key: tlsKey,
    walk_generated_on: walkOn, walk_generated: walkCode === null ? walkOn : walkCode,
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

  cm = new CModule(probeSource(icap, pcap, scap, layout.maxFrames), symbols);
  // NOTE: before any probe is attached, as every probe reads the key.
  if (new NativeFunction(cm.flambe_stacks_init, 'int', [])() !== 0) {
    throw new Error('pthread_key_create failed');
  }
  natives.stacksFini = new NativeFunction(cm.flambe_stacks_fini, 'void', []);
  chooseWalk(layout.walk, layout.maxFrames, walkEmitError);
  natives.quiesce = new NativeFunction(cm.flambe_quiesce, 'int',
    ['pointer', 'int', 'pointer', 'int', 'pointer', 'int']);
  natives.resume = new NativeFunction(cm.flambe_resume, 'void', ['pointer', 'int']);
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
    walk: walk,
    walkFallback: walkFallback,
    mainModule: main === null ? null
      : { name: main.name, path: main.path || null,
          base: main.base.toString(), size: main.size },
  };
}

rpc.exports = {
  /*
   * `layout` is where the host put the rings: {name, size, rings: [{offset,
   * capacity} x 3], maxFrames}, instrumentation, thread states, then stacks. With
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
      listener = whileQuiesced([address], function () {
        const l = Interceptor.attach(ptr(address), cm, ptr(index));
        Interceptor.flush();
        return l;
      });
    } catch (e) {
      probeNames.pop();
      return { ok: false, error: e.message };
    }
    probes.set(key, { listener: listener, index: index });
    return { ok: true, index: index };
  },

  uninstrument: function (index) {
    for (const [key, probe] of probes) {
      if (probe.index === index) {
        try {
          whileQuiesced([key], function () {
            probe.listener.detach();
            Interceptor.flush();
          });
        } catch (e) {
          return { ok: false, error: e.message };
        }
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
    return { ok: true, stopped: stopPoller() };
  },

  /*
   * Frida calls this as the script unloads. Unloading frees the CModule and
   * detaches whatever is still attached, with the target running on, so both
   * are done here first: the poller is stopped, and the probes come off with
   * the target's threads held still (issue #32).
   */
  dispose: function () {
    if (cm === null) return;
    stopPoller();
    if (probes.size !== 0) {
      try {
        whileQuiesced(Array.from(probes.keys()), function () {
          for (const probe of probes.values()) probe.listener.detach();
          Interceptor.flush();
        });
        probes.clear();
      } catch (e) {
        // NOTE: nothing to report to; the unload detaches what is left.
      }
    }
    // NOTE: last, once no probe reads the key, and whether or not the probes
    // came off: the key's destructor goes with the CModule either way.
    natives.stacksFini();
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
    const stacks = drainStacks(cap);
    return {
      names: probeNames,
      quads: events.quads,
      eventsDropped: events.dropped,
      eventsPending: events.pending,
      states: states.flat,
      statesDropped: states.dropped,
      statesPending: states.pending,
      stacks: stacks.flat,
      threadNames: threadNames(),
    };
  },

  stats: function () {
    return {
      transport: transport,
      instrumentationWritten: ihead === null ? 0 : ihead.readU64().toNumber(),
      statesWritten: phead === null ? 0 : phead.readU64().toNumber(),
      stackRecordsWritten: shead === null ? 0 : shead.readU64().toNumber(),
      polling: pollerRunning !== null && pollerRunning.readS32() !== 0,
      probes: probeNames.length,
      denied: denyCount === null ? 0 : denyCount.readS32(),
    };
  },
};
