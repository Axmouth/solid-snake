import socket, sys, time, threading
HOST, PORT = "127.0.0.1", 18080
TOTAL = int(sys.argv[1]) if len(sys.argv) > 1 else 6000
CONC  = int(sys.argv[2]) if len(sys.argv) > 2 else 16
REQ = b"GET /hello HTTP/1.1\r\nHost: x\r\n\r\n"
per_conn = TOTAL // CONC

def read_response(sock, buf):
    while b"\r\n\r\n" not in buf:
        d = sock.recv(4096)
        if not d: return None, buf
        buf += d
    head, rest = buf.split(b"\r\n\r\n", 1)
    cl = 0
    for line in head.split(b"\r\n"):
        if line.lower().startswith(b"content-length:"):
            cl = int(line.split(b":",1)[1].strip())
    while len(rest) < cl:
        d = sock.recv(4096)
        if not d: return None, rest
        rest += d
    return rest[:cl], rest[cl:]

done = [0]
def worker():
    s = socket.create_connection((HOST, PORT))
    buf = b""
    for _ in range(per_conn):
        s.sendall(REQ)
        body, buf = read_response(s, buf)
        if body is None: break
        done[0] += 1
    s.close()

start = time.perf_counter()
ts = [threading.Thread(target=worker) for _ in range(CONC)]
for t in ts: t.start()
for t in ts: t.join()
dur = time.perf_counter() - start
print(f"{done[0]} keep-alive requests in {dur:.3f}s  =>  {done[0]/dur:.0f} req/s  ({dur/max(done[0],1)*1e6:.1f} us/req)")
