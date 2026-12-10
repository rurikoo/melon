#pragma once

// GCC < 14 lacks Clang's __has_feature() macro, which Bionic's sys/cdefs.h (under -O2/-O3) and WriteProtected.h use unconditionally
#ifndef __has_feature
#define __has_feature(x) 0
#endif

#ifdef __cplusplus
#include <atomic>

// GCC does not accept C11 _Atomic(T) in C++17 mode (unlike Clang/C++23); map it to std::atomic<T>
// so third_party/mcpe-linker builds with both GCC and Clang
#ifndef _Atomic
#define _Atomic(T) std::atomic<T>
#endif

using std::atomic_int;
#endif
