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
 *
 * With `--calls N` it is instead a short-lived program, for launch mode: each
 * of its two threads calls flambe_probe_a N times, and then it ends the way
 * `--exit` says (see `run_bounded`). It writes its counts to the file
 * `--report` names, since a launched target's stdout is a pipe Frida holds.
 * With `--dlopen PATH` it then opens the library at PATH (library.c) and
 * calls into it.
 */

#include <dlfcn.h>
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

/* With `--calls N`, each thread's calls before the program ends; 0 runs until
 * a signal. */
static long bounded_calls;

/* How a bounded run ends. */
enum exit_mode {
  EXIT_RETURN, /* return from main */
  EXIT_EXIT,   /* exit() from main */
  EXIT_UNDERSCORE, /* _exit() from main, which skips atexit handlers */
  EXIT_THREAD, /* exit() from the worker while main is still calling */
  EXIT_ABORT,  /* abort() */
  EXIT_KILL,   /* SIGKILL to itself */
};
static enum exit_mode exit_mode = EXIT_RETURN;

/* Each bounded thread's finished trips through call_probes, each written by
 * its thread alone. calls_a and the rest are bumped by both threads without
 * a lock, so they can lose an increment; these cannot, so they are the ground
 * truth a capture's counts are checked against. */
static volatile unsigned long long loops_main, loops_worker;

/* With `--exit thread`, main's loops when the worker called exit(). */
static volatile unsigned long long main_at_exit;

/* Where a bounded run writes its counts, or NULL. */
static const char *report_path;

/* With `--dlopen PATH`, a library a bounded run opens after its calls, and
 * the calls it then makes into it (`--library-calls N`). */
static const char *library_path;
static long library_calls_wanted = 10;

/* With `--library-delay MS`, how long a bounded run waits between opening the
 * library and calling into it. */
static long library_delay_ms;

/* The library's own count of calls into it, constructor's included, or 0. */
static unsigned long long library_calls;

/* With `--report-env NAME`, an environment variable whose value the report
 * carries, as `env=VALUE` (`env=` when unset). */
static const char *report_env;

/* With `--chatter BYTES`, how much a bounded run writes to stdout and to
 * stderr before its calls: a launched program's output goes to pipes Frida
 * holds, and a program that writes more than a pipe holds must not block. */
static long chatter_bytes;

/* With `--linger MS`, how long a bounded run waits before it ends, so a host
 * can still ask it things. */
static long linger_ms;

/* CLOCK_UPTIME_RAW at the first statement of main, the clock every event in a
 * capture is stamped with. */
static unsigned long long main_ns;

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

/* Write the call counts and main's start to the report file. An atexit
 * handler, so that with `--exit thread` the counts are read as late as
 * they can be. */
static void write_report(void) {
  FILE *f;
  if (report_path == NULL)
    return;
  f = fopen(report_path, "w");
  if (f == NULL)
    return;
  fprintf(f,
          "loops main=%llu worker=%llu main_at_exit=%llu library=%llu "
          "env=%s main_ns=%llu exit_ns=%llu\n",
          loops_main, loops_worker, main_at_exit, library_calls,
          report_env != NULL && getenv(report_env) != NULL ? getenv(report_env) : "",
          main_ns,
          (unsigned long long) clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
  fclose(f);
}

static enum exit_mode parse_exit_mode(const char *mode) {
  if (strcmp(mode, "exit") == 0)
    return EXIT_EXIT;
  if (strcmp(mode, "_exit") == 0)
    return EXIT_UNDERSCORE;
  if (strcmp(mode, "thread") == 0)
    return EXIT_THREAD;
  if (strcmp(mode, "abort") == 0)
    return EXIT_ABORT;
  if (strcmp(mode, "kill") == 0)
    return EXIT_KILL;
  return EXIT_RETURN;
}

static void bounded_loop(volatile unsigned long long *loops) {
  long i;
  for (i = 0; i < bounded_calls; i++) {
    call_probes();
    *loops += 1;
  }
}

static void *bounded_worker(void *arg) {
  (void) arg;
  pthread_setname_np("flambe-worker");
  bounded_loop(&loops_worker);
  if (exit_mode == EXIT_THREAD) {
    main_at_exit = loops_main;
    exit(0);
  }
  return NULL;
}

/* Open the library `--dlopen` names and call into it, or say why not on
 * stderr. Its constructor makes one call before dlopen returns. */
static void call_library(void) {
  void *library;
  void (*probe)(void);
  unsigned long long (*calls)(void);
  long i;

  library = dlopen(library_path, RTLD_NOW);
  if (library == NULL) {
    fprintf(stderr, "dlopen: %s\n", dlerror());
    return;
  }
  probe = (void (*)(void)) dlsym(library, "flambe_library_probe");
  calls = (unsigned long long (*)(void)) dlsym(library, "flambe_library_calls");
  if (probe == NULL || calls == NULL) {
    fprintf(stderr, "dlsym: %s\n", dlerror());
    return;
  }
  if (library_delay_ms > 0)
    usleep((useconds_t) library_delay_ms * 1000);
  for (i = 0; i < library_calls_wanted; i++)
    probe();
  library_calls = calls();
}

/* Write `chatter_bytes` of text to stdout and to stderr. */
static void chatter(void) {
  static const char line[] = "flambe test target chatter, to fill a pipe\n";
  long written;
  for (written = 0; written < chatter_bytes; written += (long) sizeof line - 1) {
    fputs(line, stdout);
    fputs(line, stderr);
  }
  fflush(stdout);
  fflush(stderr);
}

/* A short-lived run: both threads make their calls, and the program ends the
 * way `--exit` says. The loop counts are exact for every mode but `thread`,
 * where main is still calling while the worker exits, so one call of main's
 * can be under way and not counted. */
static int run_bounded(void) {
  pthread_t t;
  atexit(write_report);
  if (chatter_bytes > 0)
    chatter();
  pthread_create(&t, NULL, bounded_worker, NULL);
  if (exit_mode == EXIT_THREAD) {
    /* NOTE: main never stops; the worker's exit() ends it mid-call. */
    for (;;) {
      call_probes();
      loops_main += 1;
    }
  }
  bounded_loop(&loops_main);
  pthread_join(t, NULL);
  if (library_path != NULL)
    call_library();
  if (linger_ms > 0)
    usleep((useconds_t) linger_ms * 1000);
  switch (exit_mode) {
  case EXIT_EXIT:
    exit(0);
  case EXIT_UNDERSCORE:
    write_report();
    _exit(0);
  case EXIT_ABORT:
    write_report();
    abort();
  case EXIT_KILL:
    write_report();
    kill(getpid(), SIGKILL);
    for (;;)
      pause();
  default:
    return 0;
  }
}

int main(int argc, char **argv) {
  pthread_t t;
  int i;

  main_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
  for (i = 1; i < argc; i++) {
    if (strcmp(argv[i], "--fast") == 0)
      work_iterations = 0;
    else if (strcmp(argv[i], "--work") == 0 && i + 1 < argc)
      work_iterations = atoi(argv[++i]);
    else if (strcmp(argv[i], "--detour") == 0)
      detour = 1;
    else if (strcmp(argv[i], "--depth") == 0 && i + 1 < argc)
      depth = atoi(argv[++i]);
    else if (strcmp(argv[i], "--calls") == 0 && i + 1 < argc)
      bounded_calls = atol(argv[++i]);
    else if (strcmp(argv[i], "--exit") == 0 && i + 1 < argc)
      exit_mode = parse_exit_mode(argv[++i]);
    else if (strcmp(argv[i], "--report") == 0 && i + 1 < argc)
      report_path = argv[++i];
    else if (strcmp(argv[i], "--dlopen") == 0 && i + 1 < argc)
      library_path = argv[++i];
    else if (strcmp(argv[i], "--library-calls") == 0 && i + 1 < argc)
      library_calls_wanted = atol(argv[++i]);
    else if (strcmp(argv[i], "--library-delay") == 0 && i + 1 < argc)
      library_delay_ms = atol(argv[++i]);
    else if (strcmp(argv[i], "--report-env") == 0 && i + 1 < argc)
      report_env = argv[++i];
    else if (strcmp(argv[i], "--chatter") == 0 && i + 1 < argc)
      chatter_bytes = atol(argv[++i]);
    else if (strcmp(argv[i], "--linger") == 0 && i + 1 < argc)
      linger_ms = atol(argv[++i]);
  }
  if (bounded_calls > 0)
    return run_bounded();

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
