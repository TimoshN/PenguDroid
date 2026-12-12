// Diagnostic/platform-source build only. Do not mix the NDK's __ndk1
// runtime into the Android platform process. Include __config_site first so
// it cannot subsequently overwrite the namespace selection in an NDK header.
// This selects names, not ABI compatibility: validate compiled classes and
// callbacks against the pinned platform libc++ before using the library.
#include <__config_site>
#undef _LIBCPP_ABI_NAMESPACE
#define _LIBCPP_ABI_NAMESPACE __1
