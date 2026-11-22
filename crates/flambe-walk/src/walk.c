/*
 * The probe's stack walk in C. The host puts this file ahead of the rest of
 * the probe (flambe-aquisition's probe.c), and Frida's tcc compiles both in
 * the target. arm64.s is the same walk in assembly, and must do exactly what
 * this does; the crate's tests hold it to this file, compiled natively.
 *
 * NOTE: so this must stay plain C that tcc and clang both compile. It
 * includes only <glib.h>, for gsize, guint and guint64: in the target that
 * is Frida's own, and in the native build it is the stand-in in c/.
 */

#include <glib.h>

/* User addresses fit in 47 bits; above them is a pointer signature. */
#define PC_MASK 0x00007fffffffffffULL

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
 * NOTE: this is the reference for walk_assembled() (arm64.s), which must do
 * exactly this, and the walk wherever that one is not in use. It takes
 * registers, not a GumCpuContext, so that the assembled one need know nothing
 * of Gum's types, and max_frames, so that it need not be built for one.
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
