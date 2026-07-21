import socket, sys, time, threading

HOST, PORT = "127.0.0.1", 18080
TOTAL = int(sys.argv[1]) if len(sys.argv) > 1 else 3000
CONC = int(sys.argv[2]) if len(sys.argv) > 2 else 8
REQ = b"GET /hello HTTP/1.1\r\nHost: x\r\n\r\n"

counter = {"n": 0}
lock = threading.Lock()
def next_i():
    with lock:
        if counter["n"] >= TOTAL:
            return None
        counter["n"] += 1
        return counter["n"]

def worker():
    while next_i() is not None:
        try:
            s = socket.create_connection((HOST, PORT))
            s.sendall(REQ)
            # read until close (Connection: close)
            while s.recv(4096):
                pass
            s.close()
        except Exception as e:
            print("err", e); return

start = time.perf_counter()
threads = [threading.Thread(target=worker) for _ in range(CONC)]
for t in threads: t.start()
for t in threads: t.join()
dur = time.perf_counter() - start
print(f"{TOTAL} requests in {dur:.3f}s  =>  {TOTAL/dur:.0f} req/s  ({dur/TOTAL*1e6:.1f} us/req)")
