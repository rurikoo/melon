#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum {
    MELON_RTLD_LAZY     = 1u << 0,
    MELON_RTLD_NOW      = 1u << 1,
    MELON_RTLD_LOCAL    = 1u << 2,
    MELON_RTLD_GLOBAL   = 1u << 3,
    MELON_RTLD_NOLOAD   = 1u << 4,
    MELON_RTLD_NODELETE = 1u << 5,
};

typedef struct melon_symbol {
    const char* name;
    void* addr;
} melon_symbol;

typedef struct melon_hook {
    const char* name;
    void* replacement;
    void* original;
} melon_hook;

typedef struct melon_dl_info {
    const char* fname;
    void* fbase;
    const char* sname;
    void* saddr;
} melon_dl_info;

typedef void (*melon_dladdr_cb)(const melon_dl_info* info, void* ctx);

void melon_linker_init(void);
void melon_update_ld_library_path(const char* ld_library_path);

void* melon_load_library(const char* name, const melon_symbol* symbols, size_t count);
int melon_unload_library(void* handle);
void melon_retire_library(void* handle);
bool melon_relocate(void* handle, const melon_symbol* symbols, size_t count);

void* melon_dlopen(const char* filename, uint32_t flags);
void* melon_dlopen_hooks(
    const char* filename,
    uint32_t flags,
    melon_hook* hooks,
    size_t count,
    bool* hooks_skipped
);
void* melon_dlsym(void* handle, const char* symbol);
void* melon_dlsym_default(const char* symbol);
int melon_dlclose(void* handle);
const char* melon_dlerror(void);

bool melon_dladdr(const void* addr, melon_dladdr_cb cb, void* ctx);
size_t melon_get_library_base(void* handle);
bool melon_get_library_code_region(void* handle, size_t* base, size_t* size);

#ifdef __cplusplus
}
#endif
