# Runs under python3 -I -S with an empty environment and no inherited sockets.
# Install a syscall allowlist before compiling any user code. Fail closed.
import ctypes
import json
import resource
import sys
import textwrap
import math

def isolate():
    resource.setrlimit(resource.RLIMIT_AS, (384 << 20, 384 << 20))
    resource.setrlimit(resource.RLIMIT_CPU, (30, 32))
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    lib = ctypes.CDLL('libseccomp.so.2')
    lib.seccomp_init.restype = ctypes.c_void_p
    policy = ctypes.c_void_p(lib.seccomp_init(0x00050001))  # EPERM
    if not policy:
        raise RuntimeError("cannot create syscall filter")
    for name in b"read write close brk mmap munmap mremap mprotect madvise futex clock_gettime getrandom rt_sigreturn exit exit_group".split():
        number = lib.seccomp_syscall_resolve_name(name)
        if number < 0 or lib.seccomp_rule_add(policy, 0x7fff0000, number, 0):
            raise RuntimeError("cannot define syscall filter")
    if lib.seccomp_load(policy):
        raise RuntimeError("cannot install syscall filter")

def run(task):
    items = [{"json": value} for value in task["items"]]
    scope = {"_items": items, "math": math, "json": json, "print": lambda *args, **kw: None}
    script = "def execute(_item, _itemIndex):\n" + textwrap.indent(task["code"], "    ")
    exec(compile(script, "<Code>", "exec"), scope)
    execute = scope["execute"]
    if task["each"]:
        return [execute(item, i) for i, item in enumerate(items)]
    return execute(items[0] if items else None, 0)

try:
    task = json.load(sys.stdin)
    isolate()
    output = json.dumps({"Ok": run(task)}, allow_nan=False)
except BaseException as exc:
    output = json.dumps({"Err": "Python: " + str(exc)[:1024]})
sys.stdout.write(output)
