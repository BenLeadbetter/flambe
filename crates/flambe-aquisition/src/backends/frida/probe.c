/*
 * The probe: Flambé's CModule, compiled by Frida's tcc inside the target. The
 * host embeds this file in the agent script, and the agent's probeSource()
 * (agent.js) defines its parameters ahead of it.
 *
 * NOTE: tcc resolves #include only against Frida's built-in headers, so this
 * file can't include one of ours. The agent defines ICAPACITY, PCAPACITY,
 * SCAPACITY, MAX_DENY, CLOCK_UPTIME_RAW, MAX_HELD and MAX_FRAMES.
 */

#include <gum/guminterceptor.h>

#ifndef ICAPACITY
#error "ICAPACITY is defined by the agent"
#endif
#ifndef PCAPACITY
#error "PCAPACITY is defined by the agent"
#endif
#ifndef SCAPACITY
#error "SCAPACITY is defined by the agent"
#endif
#ifndef MAX_DENY
#error "MAX_DENY is defined by the agent"
#endif
#ifndef CLOCK_UPTIME_RAW
#error "CLOCK_UPTIME_RAW is defined by the agent"
#endif
#ifndef MAX_HELD
#error "MAX_HELD is defined by the agent"
#endif
#ifndef MAX_FRAMES
#error "MAX_FRAMES is defined by the agent"
#endif

#define IMASK (ICAPACITY - 1)
#define PMASK (PCAPACITY - 1)
#define SMASK (SCAPACITY - 1)

/* <mach/thread_info.h> */
#define THREAD_BASIC_INFO 3
#define THREAD_BASIC_INFO_COUNT 10

/* <mach/arm/thread_status.h>: x0-x28, fp, lr, sp, pc, cpsr and padding. */
#define ARM_THREAD_STATE64 6
#define ARM_THREAD_STATE64_COUNT 68
#define ARM_PC_SLOT 32
/* User addresses fit in 47 bits; above them is a pointer signature. */
#define PC_MASK 0x00007fffffffffffULL

/* How far past a function's start Gum may rewrite its prologue. */
#define PROLOGUE_SPAN 32
#define QUIESCE_ATTEMPTS 1000
#define QUIESCE_STEP_US 20

/* See take_stack(). */
#define MAX_OPEN 64
#define SEEN_BITS 10
#define SEEN (1 << SEEN_BITS)
#define SEEN_SHIFT (64 - SEEN_BITS)
#define MAX_STACK_ID 0x7fffffff

typedef struct {
  guint32 kind;      /* bit 0: 0 = enter, 1 = leave; an entry's others: its stack id */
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

/* One record of a stack: see push_stack(). */
typedef struct {
  guint32 tag;       /* (stack id << 1) | 0 for the head, | 1 for a frame */
  guint32 value;     /* the head's frame count, a frame's index */
  guint32 thread;
  volatile gint seq;
  guint64 ts;        /* the head's parent stack id, a frame's return address */
} SRec;

/* A stack this thread has sent, and under which of the ring's epochs. */
typedef struct {
  guint64 hash;
  guint32 id;
  guint32 epoch;
} Seen;

/* An instrumented call this thread has entered and not yet left. */
typedef struct {
  gsize entry_sp;
  gsize entry_fp;
  guint32 id;
  guint32 pad;
} Open;

/* One thread's state: see tls_get(). */
typedef struct {
  gsize stack_top;
  guint32 depth;
  guint32 pad;
  Open open[MAX_OPEN];
  Seen seen[SEEN];
} Tls;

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
extern SRec srecords[];
extern volatile gssize shead;
extern volatile guint32 stacks_epoch;
extern volatile gint next_stack_id;
/* Nonzero once the assembled walk has passed its check; see chooseWalk(). */
extern volatile gint walk_assembled_on;
extern gulong tls_key;
extern guint32 deny_list[];
extern gint deny_count;
extern gint poller_stop;
extern gint poller_running;
extern gint poller_thread;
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
extern int thread_suspend (guint thread);
extern int thread_resume (guint thread);
extern int thread_get_state (guint thread, int flavor, void * state,
                             guint * count);
extern int pthread_key_create (gulong * key, void (* destructor) (gpointer));
extern int pthread_key_delete (gulong key);
extern gpointer pthread_getspecific (gulong key);
extern int pthread_setspecific (gulong key, gpointer value);
extern gpointer pthread_self (void);
extern gpointer pthread_get_stackaddr_np (gpointer thread);

/* The walk as machine code the host assembled: see loadWalk() and the
 * flambe-walk crate. */
extern guint walk_assembled (gsize lr, gsize fp, gsize sp, gsize top,
                             gsize stop_fp, gsize * frames, guint64 * hash,
                             gsize max_frames);

void flambe_resume (guint * held, gint n);

/*
 * Which of flambe_quiesce()'s held threads the current pass let go.
 *
 * NOTE: like every other piece of writable state here, it lives in memory the
 * agent allocated, not in the CModule's own data.
 */
extern gint let_go[];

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
reserve_n (volatile gssize * head, gssize n)
{
  return (gssize) (g_atomic_pointer_add) (head, n);
}

static gssize
reserve (volatile gssize * head)
{
  return reserve_n (head, 1);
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

/* ------------------------------------------------------------------ stacks */

/*
 * At each entry the probe takes the stack the call was made from, so the host
 * can show how a call was reached, uninstrumented callers and all
 * (docs/spike-call-stacks.md). It walks the frame-pointer chain only up to the
 * nearest instrumented caller, and names the stack with an id. It sends a
 * stack's frames the first time this thread reaches it, and from then on only
 * its id, in the entry record's kind. A stack stopped at an instrumented caller
 * names that call's stack as its parent, and the host joins them up.
 */

static void
tls_free (gpointer data)
{
  g_free (data);
}

/*
 * This thread's state: where its stack ends, the stacks it has sent, and the
 * instrumented calls it is inside. NULL if it cannot be had.
 *
 * NOTE: g_malloc0 is Frida's own heap, not the target's malloc, so a probe on
 * malloc cannot re-enter here. The key's destructor frees it as the thread
 * exits; see flambe_stacks_init().
 */
static Tls *
tls_get (void)
{
  Tls * t = pthread_getspecific (tls_key);

  if (t == NULL)
  {
    t = g_malloc0 (sizeof (Tls));
    if (t == NULL)
      return NULL;
    t->stack_top = (gsize) pthread_get_stackaddr_np (pthread_self ());
    if (pthread_setspecific (tls_key, t) != 0)
    {
      g_free (t);
      return NULL;
    }
  }
  return t;
}

/*
 * NOTE: a macro, not a function: tcc does not inline, and a call per frame was
 * a third of the walk in the spike.
 */
#define MIX(h, v) do { (h) ^= (v); (h) *= 0x9E3779B97F4A7C15ULL; (h) ^= (h) >> 29; } while (0)

/*
 * Walk the frame-pointer chain from the probed function's caller outwards,
 * into frames, and hash what it finds into *hash. Returns how many frames.
 *
 * At entry the probed function has not run its prologue, so the saved
 * registers are its caller's: lr is the return address into the caller, and
 * fp is the caller's frame record, a {caller's fp, return address} pair. Each
 * further frame is two loads. A record is only read if it lies on this
 * thread's stack (from sp up to top), above the one before it, so a broken
 * chain ends the walk rather than faulting.
 *
 * With stop_fp, the walk ends at the frame record whose saved fp is stop_fp.
 * That record belongs to the enclosing instrumented call, and Frida replaced
 * its return address with its own on-leave trampoline, so the return address
 * in it is no caller at all.
 *
 * The bounds are checked so that none can wrap: a corrupt saved fp just
 * below 2^64 must not pass as f + 16 <= top. top is a stack's top, never
 * below 16.
 *
 * NOTE: this is the reference for walk_assembled() (flambe-walk's arm64.s),
 * which must do exactly this, and the walk wherever that one is not in use.
 * It takes registers, not a GumCpuContext, so that the assembled one need
 * know nothing of Gum's types, and max_frames, so that it need not be built
 * for one.
 */
guint
flambe_walk_c (gsize lr, gsize fp, gsize sp, gsize top, gsize stop_fp,
               gsize * frames, guint64 * hash, gsize max_frames)
{
  guint64 h = *hash;
  gsize floor = sp;
  gsize f = fp;
  guint n = 1;

  frames[0] = lr & PC_MASK;
  MIX (h, frames[0]);

  while ((f & 7) == 0 && f >= floor && f <= top - 16 && n != max_frames)
  {
    gsize * record = (gsize *) f;
    gsize next = record[0];

    if (stop_fp != 0 && next == stop_fp)
      break;
    /* The outermost record, the thread's entry point, returns to nothing. */
    if (record[1] == 0)
      break;
    frames[n] = record[1] & PC_MASK;
    MIX (h, frames[n]);
    n++;
    floor = f + 16;
    f = next;
  }

  *hash = h;
  return n;
}

/*
 * A new stack id, unique across every thread, or 0 once they have run out.
 *
 * NOTE: a CModule has an atomic add but no compare-and-swap, which is why the
 * table of sent stacks is per thread, and why ids come from an add.
 */
static guint32
new_stack_id (void)
{
  gint id = g_atomic_int_add (&next_stack_id, 1) + 1;

  if (id <= 0 || (guint32) id > MAX_STACK_ID)
    return 0;
  return (guint32) id;
}

/*
 * Send a stack: a head record, then a record per frame, in slots reserved
 * together so no other thread's records come between. Each frame record
 * names its stack and its place in it, so the host can tell a stack it has
 * whole from one it lost a record of (backends/frida/stacks.rs).
 */
static void
push_stack (guint32 thread, guint32 id, guint32 parent, const gsize * frames, guint n)
{
  gssize first = reserve_n (&shead, (gssize) n + 1);
  SRec * r = &srecords[first & SMASK];
  guint i;

  r->tag = id << 1;
  r->value = n;
  r->thread = thread;
  r->ts = parent;
  commit (&r->seq, first);
  for (i = 0; i != n; i++)
  {
    gssize slot = first + 1 + i;

    r = &srecords[slot & SMASK];
    r->tag = (id << 1) | 1;
    r->value = i;
    r->thread = thread;
    r->ts = frames[i];
    commit (&r->seq, slot);
  }
}

/*
 * Forget the calls this thread has returned from: they entered at or below
 * where the stack pointer is now. Lazily, by stack pointer, so a call whose
 * probe came off before it returned is forgotten all the same.
 */
static guint32
unwind_open (Tls * t, gsize sp)
{
  guint32 d = t->depth;

  while (d != 0 && t->open[d - 1].entry_sp <= sp)
    d--;
  return d;
}

/*
 * The id of the stack this call was made from, sending it first if this
 * thread has not, or has not since the host lost some (the ring's epoch moved
 * on). 0 for none: then the host says the stack was not captured, and never
 * shows a wrong one.
 */
static guint32
take_stack (GumInvocationContext * ic, Tls * t)
{
  GumCpuContext * cpu = ic->cpu_context;
  guint32 d = unwind_open (t, cpu->sp);
  guint32 epoch = stacks_epoch;
  guint32 parent = 0;
  gsize stop_fp = 0;
  gsize frames[MAX_FRAMES];
  guint64 hash = 0;
  guint32 id = 0;
  guint n;
  Seen * seen;
  Open * o;

  /*
   * Too deep in instrumented calls to remember the one to stop at, so a walk
   * would run into a trampoline: no stack.
   */
  if (d == MAX_OPEN)
  {
    t->depth = d;
    return 0;
  }
  if (d != 0)
  {
    parent = t->open[d - 1].id;
    stop_fp = t->open[d - 1].entry_fp;
  }

  /* Inside a call with no stack, the rest of this one is not known either. */
  if (d == 0 || parent != 0)
  {
    /* The parent is part of what the stack is, so it is part of the hash. */
    MIX (hash, parent);
    n = walk_assembled_on
        ? walk_assembled (cpu->lr, cpu->fp, cpu->sp, t->stack_top, stop_fp, frames,
                          &hash, MAX_FRAMES)
        : flambe_walk_c (cpu->lr, cpu->fp, cpu->sp, t->stack_top, stop_fp, frames,
                         &hash, MAX_FRAMES);
    /* 0 marks an empty entry in the table. */
    if (hash == 0)
      hash = 1;

    seen = &t->seen[(hash * 0x9E3779B97F4A7C15ULL) >> SEEN_SHIFT];
    if (seen->hash == hash && seen->epoch == epoch)
    {
      id = seen->id;
    }
    else
    {
      id = new_stack_id ();
      if (id != 0)
      {
        seen->hash = hash;
        seen->id = id;
        seen->epoch = epoch;
        push_stack (gum_invocation_context_get_thread_id (ic), id, parent, frames, n);
      }
    }
  }

  o = &t->open[d];
  o->entry_sp = cpu->sp;
  o->entry_fp = cpu->fp;
  o->id = id;
  t->depth = d + 1;
  return id;
}

void
onEnter (GumInvocationContext * ic)
{
  Tls * t = tls_get ();
  guint32 id = t == NULL ? 0 : take_stack (ic, t);

  push_event (id << 1, ic);
}

void
onLeave (GumInvocationContext * ic)
{
  /*
   * NOTE: the function has returned, so sp is back where it was at entry and
   * the call's own entry unwinds with the rest.
   */
  Tls * t = pthread_getspecific (tls_key);

  if (t != NULL)
    t->depth = unwind_open (t, ic->cpu_context->sp);
  push_event (1, ic);
}

/*
 * The thread key behind tls_get(), whose destructor frees a thread's state as
 * it exits. Returns pthread_key_create's result.
 */
gint
flambe_stacks_init (void)
{
  return pthread_key_create (&tls_key, tls_free);
}

/*
 * Delete the key before the CModule goes: its destructor is in the CModule,
 * and a thread exiting afterwards would call into freed code.
 *
 * NOTE: the state of threads still running is left behind, as it must be: it
 * cannot be freed from here while they might be reading it.
 */
void
flambe_stacks_fini (void)
{
  pthread_key_delete (tls_key);
}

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
  flag_set (&poller_thread, (gint) self);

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

/* --------------------------------------------------------------- quiescing */

/*
 * Issue #32. Gum patches a prologue, and frees a detached probe's trampoline,
 * while the target's threads run on. Its usage counter covers a thread only
 * from just inside the trampoline to just before it leaves, so a thread at
 * either end, or halfway through a prologue being rewritten, runs into code
 * that changed or went away under it. The fix is to hold the target's threads
 * somewhere neither can happen while the probes change: see
 * flambe_quiesce().
 *
 * NOTE: a thread still inside a probed function when its probe comes off
 * holds Gum's counter up, so Gum keeps that trampoline and frees it at a later
 * flush, with the threads running. Only threads that were already inside can
 * reach it by then, and only in its last few instructions, so this narrows
 * the race to almost nothing rather than closing it.
 */

static gboolean
pc_is_safe (guint64 pc, const guint64 * ranges, gint n_ranges,
            const guint64 * prologues, gint n_prologues)
{
  gint lo = 0, hi = n_ranges;
  gint i;

  for (i = 0; i != n_prologues; i++)
  {
    if (pc >= prologues[i] && pc < prologues[i] + PROLOGUE_SPAN)
      return FALSE;
  }
  while (lo < hi)
  {
    gint mid = (lo + hi) / 2;

    if (ranges[2 * mid] <= pc)
      lo = mid + 1;
    else
      hi = mid;
  }
  return lo > 0 && pc < ranges[2 * (lo - 1) + 1];
}

/* Where a suspended thread is, or 0 when it can no longer run at all. */
static guint64
thread_pc (guint thread)
{
  guint64 state[ARM_THREAD_STATE64_COUNT / 2];
  guint count = ARM_THREAD_STATE64_COUNT;

  if (thread_get_state (thread, ARM_THREAD_STATE64, state, &count) != 0)
    return 0;
  return state[ARM_PC_SLOT] & PC_MASK;
}

static gboolean
is_held (guint thread, const guint * held, gint n)
{
  gint i;

  for (i = 0; i != n; i++)
  {
    if (held[i] == thread)
      return TRUE;
  }
  return FALSE;
}

/*
 * Suspend every thread of the target that is not Frida's or the poller's,
 * then make sure none is where flushing the Interceptor could pull code from
 * under it: outside every module (in a trampoline, Gum or this CModule), or
 * inside the prologue of a function being patched. A thread that is, is let
 * run on a little and suspended again. The modules come as sorted [start, end)
 * pairs, the functions as their start addresses.
 *
 * Returns how many threads are now held, for flambe_resume(), or -1 when they
 * would not settle and none is held.
 */
gint
flambe_quiesce (const guint64 * ranges, gint n_ranges,
                const guint64 * prologues, gint n_prologues,
                guint * held, gint max_held)
{
  guint task = mach_task_self ();
  guint self = mach_thread_self ();
  guint poller = (guint) flag_get (&poller_thread);
  gint n = 0;
  gint attempt;

  mach_port_deallocate (task, self);

  for (attempt = 0; attempt != QUIESCE_ATTEMPTS; attempt++)
  {
    guint * threads = NULL;
    guint count = 0;
    gboolean settled = TRUE;
    guint i;
    gint j;

    /* Take in threads started since the last pass, too. */
    if (task_threads (task, &threads, &count) != 0)
      break;
    for (i = 0; i != count; i++)
    {
      guint thread = threads[i];

      if (thread == self || thread == poller || is_denied (thread) ||
          is_held (thread, held, n) || n == max_held ||
          thread_suspend (thread) != 0)
      {
        mach_port_deallocate (task, thread);
        continue;
      }
      held[n++] = thread;
    }
    vm_deallocate (task, threads, count * sizeof (guint));
    if (n == max_held)
      break;

    for (j = 0; j != n; j++)
    {
      guint64 pc = thread_pc (held[j]);

      let_go[j] = pc != 0 &&
          !pc_is_safe (pc, ranges, n_ranges, prologues, n_prologues);
      if (let_go[j])
      {
        thread_resume (held[j]);
        settled = FALSE;
      }
    }
    if (settled)
      return n;

    /* Give the threads let go a moment to move on, then hold them again. */
    usleep (QUIESCE_STEP_US);
    for (j = 0; j < n; j++)
    {
      if (let_go[j] && thread_suspend (held[j]) != 0)
      {
        /* It ended meanwhile. */
        mach_port_deallocate (task, held[j]);
        n--;
        held[j] = held[n];
        let_go[j] = let_go[n];
        j--;
      }
    }
  }

  flambe_resume (held, n);
  return -1;
}

void
flambe_resume (guint * held, gint n)
{
  guint task = mach_task_self ();
  gint i;

  for (i = 0; i != n; i++)
  {
    thread_resume (held[i]);
    mach_port_deallocate (task, held[i]);
  }
}
