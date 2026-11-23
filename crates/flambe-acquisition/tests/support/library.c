/*
 * A library the integration target opens with dlopen after it has started,
 * for instrumenting a function in a module that was not loaded when the
 * probes were chosen (issue #18).
 *
 * Its constructor calls flambe_library_probe before dlopen returns, so a
 * probe that catches that call was in place before any of the library's code
 * ran.
 */

static volatile unsigned long long library_calls;

__attribute__((noinline)) void flambe_library_probe(void) {
  library_calls++;
}

__attribute__((constructor)) static void library_init(void) {
  flambe_library_probe();
}

/* The library's own count of calls to flambe_library_probe, constructor's
 * included: the ground truth for a capture. */
unsigned long long flambe_library_calls(void) {
  return library_calls;
}
