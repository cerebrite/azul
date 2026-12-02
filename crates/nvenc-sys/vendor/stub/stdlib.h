/* Minimal freestanding <stdlib.h>; nvEncodeAPI.h only needs NULL and size_t. */
#ifndef UNRAVEL_STUB_STDLIB_H
#define UNRAVEL_STUB_STDLIB_H

typedef __SIZE_TYPE__ size_t;

#ifndef NULL
#define NULL ((void *)0)
#endif

#endif
