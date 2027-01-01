"""A helper of the stop group.
store.py fill port count: keys with 1000 bytes of random data, which neither Redis nor the Mac's memory can compress.
store.py forget file: macOS forgets the contents of the file, and the next read goes to the disk."""
import ctypes, os, socket, sys, threading


def fill(port, count):
    noise = os.urandom(64 << 20)
    s = socket.create_connection(("127.0.0.1", port))

    def pair(i):
        at = i * 7919 % (len(noise) - 1000)
        return b"*3\r\n$3\r\nSET\r\n$9\r\nk%08d\r\n$1000\r\n%b\r\n" % (i, noise[at:at + 1000])

    def write():
        for start in range(0, count, 1000):
            s.sendall(b"".join(map(pair, range(start, start + 1000))))

    threading.Thread(target=write).start()
    left = count * len(b"+OK\r\n")
    while left > 0:
        left -= len(s.recv(1 << 20)) or sys.exit("Redis closed the connection")


def forget(path):
    c = ctypes.CDLL(None, use_errno=True)
    c.mmap.restype = ctypes.c_void_p
    c.mmap.argtypes = ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int64
    c.msync.argtypes = ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int
    file, size = os.open(path, os.O_RDONLY), os.path.getsize(path)
    view = c.mmap(None, size, 1, 1, file, 0)  # PROT_READ, MAP_SHARED
    if c.msync(view, size, 2):  # MS_INVALIDATE
        sys.exit(f"msync: {os.strerror(ctypes.get_errno())}")


if sys.argv[1] == "fill":
    fill(int(sys.argv[2]), int(sys.argv[3]))
else:
    forget(sys.argv[2])
