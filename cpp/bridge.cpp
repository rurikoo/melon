#include "melon.h"

#include <dlfcn.h>
#include <mcpelauncher/linker.h>

#include <climits>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <unordered_map>
#include <vector>

namespace {

// shortcut: mcpe-linker keeps g_dl_mutex static in dlfcn.cpp, so serialize bridge calls here;
// revisit if untrusted .so constructors invoke melon from another thread inside libdl.
std::recursive_mutex g_bridge_mutex;
std::once_flag g_init_once;
// mcpe-linker's soinfo::load_empty_library stores the raw `name` pointer in `soname_` without
// copying, so we keep an immutable buffer alive per virtual handle until unload succeeds.
std::unordered_map<void*, std::unique_ptr<char[]>> g_virtual_names;
std::vector<void*> g_retired_virtual_libs;

constexpr uint32_t kKnownFlags = MELON_RTLD_LAZY | MELON_RTLD_NOW | MELON_RTLD_LOCAL
    | MELON_RTLD_GLOBAL | MELON_RTLD_NOLOAD | MELON_RTLD_NODELETE;

bool translate_flags(uint32_t flags, int& out) {
    if ((flags & ~kKnownFlags) != 0) {
        return false;
    }

    int host = 0;
    if (flags & MELON_RTLD_LAZY) {
        host |= RTLD_LAZY;
    }
    if (flags & MELON_RTLD_NOW) {
        host |= RTLD_NOW;
    }
    if (flags & MELON_RTLD_LOCAL) {
        host |= RTLD_LOCAL;
    }
    if (flags & MELON_RTLD_GLOBAL) {
        host |= RTLD_GLOBAL;
    }
    if (flags & MELON_RTLD_NOLOAD) {
        host |= RTLD_NOLOAD;
    }
    if (flags & MELON_RTLD_NODELETE) {
        host |= RTLD_NODELETE;
    }

    out = host;
    return true;
}

std::unordered_map<std::string, void*> build_symbol_map(
    const melon_symbol* symbols,
    size_t count
) {
    std::unordered_map<std::string, void*> map;
    map.reserve(count);
    for (size_t i = 0; i < count; ++i) {
        if (symbols[i].name != nullptr && symbols[i].addr != nullptr) {
            map[symbols[i].name] = symbols[i].addr;
        }
    }
    return map;
}

void reap_retired_virtual_libs() {
    bool progress = true;
    while (progress && !g_retired_virtual_libs.empty()) {
        progress = false;
        for (auto it = g_retired_virtual_libs.begin(); it != g_retired_virtual_libs.end();) {
            int rc = linker::unload_library(*it);
            if (rc == 0) {
                g_virtual_names.erase(*it);
                it = g_retired_virtual_libs.erase(it);
                progress = true;
            } else {
                ++it;
            }
        }
    }
}

}  // namespace

extern "C" {

void melon_linker_init(void) {
    std::call_once(g_init_once, []() {
        std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
        linker::init();
    });
}

void melon_update_ld_library_path(const char* ld_library_path) {
    if (ld_library_path == nullptr) {
        return;
    }
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    linker::update_LD_LIBRARY_PATH(ld_library_path);
}

void* melon_load_library(const char* name, const melon_symbol* symbols, size_t count) {
    if (name == nullptr || (count > 0 && symbols == nullptr)) {
        return nullptr;
    }
    const char* slash = std::strrchr(name, '/');
    size_t base_len = std::strlen(slash != nullptr ? slash + 1 : name);
    // soinfo_alloc aborts with async_safe_fatal when strlen(soname) >= PATH_MAX
    if (base_len == 0 || base_len >= PATH_MAX) {
        return nullptr;
    }

    size_t len = std::strlen(name);
    auto owned_name = std::make_unique<char[]>(len + 1);
    std::memcpy(owned_name.get(), name, len + 1);

    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    reap_retired_virtual_libs();
    auto map = build_symbol_map(symbols, count);
    void* handle = linker::load_library(owned_name.get(), map);
    if (handle != nullptr) {
        g_virtual_names[handle] = std::move(owned_name);
    }
    return handle;
}

int melon_unload_library(void* handle) {
    if (handle == nullptr) {
        return -1;
    }
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    int rc = linker::unload_library(handle);
    if (rc == 0) {
        g_virtual_names.erase(handle);
        reap_retired_virtual_libs();
    }
    return rc;
}

void melon_retire_library(void* handle) {
    if (handle == nullptr) {
        return;
    }
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    int rc = linker::unload_library(handle);
    if (rc == 0) {
        g_virtual_names.erase(handle);
    } else if (rc == 1) {
        g_retired_virtual_libs.push_back(handle);
    }
    reap_retired_virtual_libs();
}

bool melon_relocate(void* handle, const melon_symbol* symbols, size_t count) {
    if (handle == nullptr || (count > 0 && symbols == nullptr)) {
        return false;
    }
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    auto map = build_symbol_map(symbols, count);
    linker::relocate(handle, map);
    return true;
}

void* melon_dlopen(const char* filename, uint32_t flags) {
    if (filename == nullptr) {
        return nullptr;
    }
    int host_flags = 0;
    if (!translate_flags(flags, host_flags)) {
        return nullptr;
    }
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    reap_retired_virtual_libs();
    return linker::dlopen(filename, host_flags);
}

void* melon_dlopen_hooks(
    const char* filename,
    uint32_t flags,
    melon_hook* hooks,
    size_t count,
    bool* hooks_skipped
) {
    if (hooks_skipped != nullptr) {
        *hooks_skipped = false;
    }
    if (filename == nullptr || (count > 0 && hooks == nullptr)) {
        return nullptr;
    }
    int host_flags = 0;
    if (!translate_flags(flags, host_flags)) {
        return nullptr;
    }

    std::vector<mcpelauncher_hook_t> raw_hooks;
    raw_hooks.reserve(count + 1);
    for (size_t i = 0; i < count; ++i) {
        if (hooks[i].name == nullptr || hooks[i].replacement == nullptr) {
            return nullptr;
        }
        hooks[i].original = nullptr;
        raw_hooks.push_back(mcpelauncher_hook_t{hooks[i].name, hooks[i].replacement});
    }
    raw_hooks.push_back(mcpelauncher_hook_t{nullptr, nullptr});

    android_dlextinfo extinfo{};
    extinfo.flags = ANDROID_DLEXT_MCPELAUNCHER_HOOKS;
    extinfo.mcpelauncher_hooks = raw_hooks.data();

    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    reap_retired_virtual_libs();
    void* handle = linker::dlopen_ext(filename, host_flags, &extinfo);
    if (handle != nullptr) {
        for (size_t i = 0; i < count; ++i) {
            if (raw_hooks[i].value == hooks[i].replacement) {
                linker::dlclose(handle);
                reap_retired_virtual_libs();
                if (hooks_skipped != nullptr) {
                    *hooks_skipped = true;
                }
                return nullptr;
            }
        }
        for (size_t i = 0; i < count; ++i) {
            hooks[i].original = raw_hooks[i].value;
        }
    }
    return handle;
}

void* melon_dlsym(void* handle, const char* symbol) {
    if (handle == nullptr || symbol == nullptr) {
        return nullptr;
    }
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    return linker::dlsym(handle, symbol);
}

void* melon_dlsym_default(const char* symbol) {
    if (symbol == nullptr) {
        return nullptr;
    }
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    return linker::dlsym(RTLD_DEFAULT, symbol);
}

int melon_dlclose(void* handle) {
    if (handle == nullptr) {
        return -1;
    }
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    int rc = linker::dlclose(handle);
    reap_retired_virtual_libs();
    return rc;
}

const char* melon_dlerror(void) {
    return linker::dlerror();
}

bool melon_dladdr(const void* addr, melon_dladdr_cb cb, void* ctx) {
    if (addr == nullptr || cb == nullptr) {
        return false;
    }
    Dl_info raw{};
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    if (linker::dladdr(addr, &raw) == 0) {
        return false;
    }
    melon_dl_info info{raw.dli_fname, raw.dli_fbase, raw.dli_sname, raw.dli_saddr};
    cb(&info, ctx);
    return true;
}

size_t melon_get_library_base(void* handle) {
    if (handle == nullptr) {
        return 0;
    }
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    return linker::get_library_base(handle);
}

bool melon_get_library_code_region(void* handle, size_t* base, size_t* size) {
    if (handle == nullptr || base == nullptr || size == nullptr) {
        return false;
    }
    size_t b = 0;
    size_t s = 0;
    std::lock_guard<std::recursive_mutex> lock(g_bridge_mutex);
    linker::get_library_code_region(handle, b, s);
    if (s == 0) {
        return false;
    }
    *base = b;
    *size = s;
    return true;
}

}  // extern "C"
