/*
 * A stand-in for glib.h, with only what walk.c uses, so that the native test
 * build compiles walk.c without glib.
 *
 * NOTE: only the native build sees this. In the target, tcc resolves walk.c's
 * #include <glib.h> to Frida's own.
 */

#ifndef FLAMBE_WALK_GLIB_H
#define FLAMBE_WALK_GLIB_H

#include <stdint.h>

typedef uintptr_t gsize;
typedef unsigned int guint;
typedef uint64_t guint64;

#endif
