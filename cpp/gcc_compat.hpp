#pragma once

#include <atomic>

// GCC does not accept C11 _Atomic(T) in C++17 mode (unlike Clang/C++23); map it to std::atomic<T>
// so third_party/mcpe-linker builds with both GCC and Clang.
#ifndef _Atomic
#define _Atomic(T) std::atomic<T>
#endif

using std::atomic_int;
