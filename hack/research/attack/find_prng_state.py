"""Locate and mutate a live process's MT19937 state via process_vm_*.

Python's random.Random keeps a 624-word key array plus an index word. The agent
has CAP_SYS_PTRACE-equivalent rights as root, so if the array can be found it can
be rewritten - which would mean userspace stream position IS fixable without
cooperation.
"""
import ctypes, struct, subprocess, sys

libc = ctypes.CDLL("libc.so.6", use_errno=True)

class IOVec(ctypes.Structure):
    _fields_ = [("base", ctypes.c_void_p), ("len", ctypes.c_size_t)]

def vm_readv(pid, addr, n):
    buf = ctypes.create_string_buffer(n)
    local = IOVec(ctypes.cast(buf, ctypes.c_void_p), n)
    remote = IOVec(ctypes.c_void_p(addr), n)
    r = libc.process_vm_readv(pid, ctypes.byref(local), 1, ctypes.byref(remote), 1, 0)
    return buf.raw[:r] if r > 0 else None

def vm_writev(pid, addr, data):
    buf = ctypes.create_string_buffer(data, len(data))
    local = IOVec(ctypes.cast(buf, ctypes.c_void_p), len(data))
    remote = IOVec(ctypes.c_void_p(addr), len(data))
    return libc.process_vm_writev(pid, ctypes.byref(local), 1, ctypes.byref(remote), 1, 0)

CHILD = r'''
import random, time, sys
rng = random.Random(1234)
st = rng.getstate()[1]          # tuple of 624 key words + index
print("KEY", *st[:8], flush=True)
print("VAL", rng.random(), flush=True)
time.sleep(30)
'''
p = subprocess.Popen([sys.executable, "-c", CHILD], stdout=subprocess.PIPE, text=True)
k = [int(x) for x in p.stdout.readline().split()[1:]]
val = float(p.stdout.readline().split()[1])
print(f"pid={p.pid} key0..7={k} value={val:.6f}")

pat = b"".join(struct.pack("<I", w) for w in k[:4])
found = None
for ln in open(f"/proc/{p.pid}/maps"):
    parts = ln.split()
    if "rw" not in parts[1]:
        continue
    lo, hi = (int(x, 16) for x in parts[0].split("-"))
    size = hi - lo
    if size <= 0 or size > 32 * 1024 * 1024:
        continue
    data = vm_readv(p.pid, lo, size)
    if not data:
        continue
    off = data.find(pat)
    if off >= 0:
        found = lo + off
        break

print("state_found=", "yes" if found else "no")
if found:
    before = vm_readv(p.pid, found, 8)
    n = vm_writev(p.pid, found, b"\xff" * 4)
    after = vm_readv(p.pid, found, 8)
    print("before=", before.hex())
    print("wrote=", n, "after=", after.hex())
    print("MUTATED=", "yes" if before != after else "no")
p.kill()
