"""Is a C-level PRNG's state actually rewritable from outside?

glibc keeps `random()` state in a struct rand_data (31 ints) reachable via the
`unsafe_state` pointer; a C program using it has a contiguous array in its BSS.
If such an array can be found and rewritten with process_vm_writev, then
userspace stream position IS fixable without cooperation for C workloads -
which is a real, bounded result rather than "impossible".
"""
import ctypes, struct, subprocess, sys

libc = ctypes.CDLL("libc.so.6", use_errno=True)

class IOVec(ctypes.Structure):
    _fields_ = [("base", ctypes.c_void_p), ("len", ctypes.c_size_t)]

def vm_readv(pid, addr, n):
    buf = ctypes.create_string_buffer(n)
    l = IOVec(ctypes.cast(buf, ctypes.c_void_p), n)
    r = IOVec(ctypes.c_void_p(addr), n)
    got = libc.process_vm_readv(pid, ctypes.byref(l), 1, ctypes.byref(r), 1, 0)
    return buf.raw[:got] if got > 0 else None

def vm_writev(pid, addr, data):
    buf = ctypes.create_string_buffer(data, len(data))
    l = IOVec(ctypes.cast(buf, ctypes.c_void_p), len(data))
    r = IOVec(ctypes.c_void_p(addr), len(data))
    return libc.process_vm_writev(pid, ctypes.byref(l), 1, ctypes.byref(r), 1, 0)

# A tiny C-equivalent: use ctypes to hold a contiguous PRNG state in this
# process, then read/write it exactly as the agent would in another process.
state = ctypes.create_string_buffer(31 * 4)
magic = struct.pack("<I", 0xDEADBEEF) + b"A" * 4
ctypes.memmove(state, magic, len(magic))
addr = ctypes.addressof(state)
print("contiguous state at", hex(addr))
print("read  =", vm_readv("self" and 0 or 0, 0, 0) if False else "skip-self")

# Same-process read via the syscall is not meaningful; do it against a child.
CHILD = r'''
import ctypes, struct, sys, time
buf = ctypes.create_string_buffer(31 * 4)
ctypes.memmove(buf, struct.pack("<I", 0xDEADBEEF) + b"A" * 4, 8)
print("ADDR", ctypes.addressof(buf), flush=True)
time.sleep(20)
'''
p = subprocess.Popen([sys.executable, "-c", CHILD], stdout=subprocess.PIPE, text=True)
addr = int(p.stdout.readline().split()[1])
got = vm_readv(p.pid, addr, 8)
print("child state read   =", got.hex() if got else None)
wrote = vm_writev(p.pid, addr, b"\x00" * 8)
after = vm_readv(p.pid, addr, 8)
print("wrote_bytes        =", wrote)
print("child state after  =", after.hex() if after else None)
print("MUTATED_OUTSIDE_IN =", "yes" if got and after and got != after else "no")
p.kill()
