// The probe's stack walk, flambe_walk_c() in flambe-aquisition's probe.c, as
// arm64 assembly. The host copies these bytes into the target (see lib.rs).
//
// NOTE: it must do exactly what flambe_walk_c() does, frame for frame and bit
// for bit of the hash. This crate's tests hold it to a Rust port of that walk,
// and the agent's checkWalk() holds it to the C itself before it is used.
//
// NOTE: the bytes run wherever they are copied to, so the code must stay
// position-independent: it branches only to its own numeric labels, and has
// no data, no calls and no literal pool. Only directives that mean the same in
// Mach-O and ELF are used.
//
// guint walk (gsize lr, gsize fp, gsize sp, gsize top, gsize stop_fp,
//             gsize * frames, guint64 * hash, gsize max_frames)
//
// Arguments in x0-x7. Returns the frame count in w0. Uses only registers a
// callee may clobber, and no stack:
//   x1  f, the frame record being read
//   x8  floor, the lowest address the next record may be at
//   x9  h, the hash
//   x10 n, frames written
//   x11 K, MIX's multiplier
//   x12 limit, top - 16, the highest address a record may be at
//   x13 next, the record's saved fp; x14 its return address

    .text
    .p2align 2
    .globl {walk}
{walk}:
    ldr     x9, [x6]                    // h = *hash
    mov     x8, x2                      // floor = sp
    sub     x12, x3, #16                // limit = top - 16
    mov     x10, #1                     // n = 1
    movz    x11, #0x7c15                // K = 0x9e3779b97f4a7c15
    movk    x11, #0x7f4a, lsl #16
    movk    x11, #0x79b9, lsl #32
    movk    x11, #0x9e37, lsl #48

    and     x13, x0, #0x00007fffffffffff // frames[0] = lr & PC_MASK
    str     x13, [x5], #8
    eor     x9, x9, x13                 // MIX (h, frames[0])
    mul     x9, x9, x11
    eor     x9, x9, x9, lsr #29

    // Each check ends the walk, as flambe_walk_c()'s loop condition does.
1:  tst     x1, #7                      // (f & 7) == 0
    b.ne    9f
    cmp     x1, x8                      // f >= floor
    b.lo    9f
    cmp     x1, x12                     // f <= top - 16
    b.hi    9f
    cmp     x10, x7                     // n != max_frames
    b.eq    9f

    ldp     x13, x14, [x1]              // next = record[0], record[1]
    cbz     x4, 2f                      // stop_fp != 0 &&
    cmp     x13, x4                     //   next == stop_fp
    b.eq    9f
2:  cbz     x14, 9f                     // record[1] == 0

    and     x14, x14, #0x00007fffffffffff // frames[n] = record[1] & PC_MASK
    str     x14, [x5], #8
    eor     x9, x9, x14                 // MIX (h, frames[n])
    mul     x9, x9, x11
    eor     x9, x9, x9, lsr #29
    add     x10, x10, #1                // n++
    add     x8, x1, #16                 // floor = f + 16
    mov     x1, x13                     // f = next
    b       1b

9:  str     x9, [x6]                    // *hash = h
    mov     w0, w10
    ret
8:

// The walk's length in bytes, for the host to copy it.
    .data
    .p2align 3
    .globl {len}
{len}:
    .quad   8b - {walk}
