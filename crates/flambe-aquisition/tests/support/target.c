/*
 * The M1 integration target: the shape of the viability spike's target
 * (docs/spike-instrumentation.md).
 *
 *   flambe_probe_a -> flambe_probe_b -> flambe_probe_c
 *
 * and with `--detour`, a second way to the leaf as well, which the tests of
 * the stacks taken at probe entry instrument nothing on:
 *
 *   flambe_detour -> flambe_probe_c
 *
 * and with `--depth N`, N frames of flambe_descend above flambe_probe_a, for a
 * walk that has a long way to go:
 *
 *   flambe_descend x N -> flambe_probe_a -> ...
 *
 * Compiled by the test at run time rather than checked in built, so the test
 * exercises the real thing -- attach to an unmodified, already-running process
 * -- on whatever machine it runs on.
 *
 * Deliberate details:
 *   - noinline, or -O0 aside, there is no function left to instrument;
 *   - the leaf spins rather than sleeps, so sampled stacks actually land in it;
 *   - a worker thread, so thread attribution is exercised rather than assumed;
 *   - call counts printed at exit, so a trace can be checked against ground truth.
 */

#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static volatile unsigned long long sink;
static volatile int stop_flag;
static volatile int report_flag;
static volatile unsigned long long calls_a, calls_b, calls_c;

/* Iterations of work in the leaf. `--fast` sets it to zero, and `--work N`
 * to N, for a chosen call rate.
 *
 * Two workloads, for two questions. The default (~50 us per call) is a
 * realistic one: it answers "what does profiling cost a program that is doing
 * something", and it is slow enough that sampled stacks land inside the leaf.
 * `--fast` makes the call almost pure call-and-return, so that the per-boundary
 * probe cost dominates the measurement instead of hiding under the workload --
 * which is the shape M0 used to get its 84 ns figure. */
static int work_iterations = 20000;

/* Whether each loop also takes the detour to the leaf. */
static int detour;

/* Frames of flambe_descend above flambe_probe_a. */
static int depth;

__attribute__((noinline)) void flambe_probe_c(void) {
  int i;
  calls_c++;
  for (i = 0; i < work_iterations; i++)
    sink += (unsigned long long) i;
}

__attribute__((noinline)) void flambe_probe_b(void) {
  calls_b++;
  flambe_probe_c();
}

__attribute__((noinline)) void flambe_probe_a(void) {
  calls_a++;
  flambe_probe_b();
}

/* The second caller of the leaf, with `--detour`. Not named flambe_probe_*, so
 * the tests that list those see the same three. */
__attribute__((noinline)) void flambe_detour(void) {
  flambe_probe_c();
}

/* Not a tail call, so that each level keeps its frame. */
__attribute__((noinline)) void flambe_descend(int n) {
  if (n == 0)
    flambe_probe_a();
  else
    flambe_descend(n - 1);
  sink += 1;
}

static void call_probes(void) {
  if (depth > 0)
    flambe_descend(depth - 1);
  else
    flambe_probe_a();
}

/* Never instrumented by the test: it is the check that we get only what we ask
 * for. An event naming it is a failure, not a curiosity. */
__attribute__((noinline)) void flambe_never_instrumented(void) {
  sink += 1;
}

static void on_signal(int signum) {
  (void) signum;
  stop_flag = 1;
}

/*
 * SIGUSR1 asks for a counter reading. Only a flag is set here; the printing
 * happens in the main loop, because printf is not async-signal-safe.
 *
 * Used only by the signal-responsiveness measurement — whether being sampled
 * costs the target its ability to answer signals promptly, given that
 * suspending threads is the one thing the sampler does that a target could
 * notice. (Measured: it does not.) The throughput measurements publish counters
 * on a timer instead, so that the harness never depends on the mechanism it is
 * measuring.
 */
static void on_report(int signum) {
  (void) signum;
  report_flag = 1;
}

static void report_counters(void) {
  printf("counters a=%llu b=%llu c=%llu ns=%llu\n", calls_a, calls_b, calls_c,
         (unsigned long long) clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
  fflush(stdout);
}

/*
 * Counters are also reported unprompted, roughly every 100 ms.
 *
 * A measurement scoped to a window needs a reading at each end, and asking for
 * one costs a signal — which is exactly what a profiler under test might be
 * interfering with. Publishing them on a timer instead means the harness only
 * has to read, and each line carries the target's own `CLOCK_UPTIME_RAW`, so
 * the window it measures is exact even when the reading is a little late.
 */
static void maybe_report(void) {
  static unsigned long long next_ns = 0;
  unsigned long long now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
  if (now < next_ns)
    return;
  next_ns = now + 100000000ULL;
  report_counters();
}

static void *worker(void *arg) {
  (void) arg;
  /* NOTE: macOS names only the calling thread. The tests look for it. */
  pthread_setname_np("flambe-worker");
  while (!stop_flag) {
    call_probes();
    if (detour)
      flambe_detour();
    flambe_never_instrumented();
  }
  return NULL;
}

int main(int argc, char **argv) {
  pthread_t t;
  int i;

  for (i = 1; i < argc; i++) {
    if (strcmp(argv[i], "--fast") == 0)
      work_iterations = 0;
    else if (strcmp(argv[i], "--work") == 0 && i + 1 < argc)
      work_iterations = atoi(argv[++i]);
    else if (strcmp(argv[i], "--detour") == 0)
      detour = 1;
    else if (strcmp(argv[i], "--depth") == 0 && i + 1 < argc)
      depth = atoi(argv[++i]);
  }

  signal(SIGINT, on_signal);
  signal(SIGTERM, on_signal);
  signal(SIGUSR1, on_report);

  printf("pid=%d\n", (int) getpid());
  printf("ready\n");
  fflush(stdout);

  pthread_create(&t, NULL, worker, NULL);
  while (!stop_flag) {
    call_probes();
    if (detour)
      flambe_detour();
    flambe_never_instrumented();
    maybe_report();
    if (report_flag) {
      report_flag = 0;
      printf("usr1 acknowledged\n");
      fflush(stdout);
    }
  }
  pthread_join(t, NULL);

  printf("calls a=%llu b=%llu c=%llu\n", calls_a, calls_b, calls_c);
  fflush(stdout);
  return 0;
}
