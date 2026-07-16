# The proof-of-concept poll-all server: several connections served concurrently on one thread,
# with no scheduler and no coroutines. The event loop holds every operation in flight as data
# (parallel lists of op handle, kind, and connection) and parks in one __poll over all of them, so
# a connection that is slow to send its request never blocks a fast one. This is deliberately the
# hard way to write it: the per-connection logic is decomposed into completions, which is exactly
# the state-machine work coroutines will do for free later. Run it and race two clients:
#
#   cargo run -p solid-snake-compiler -- examples/poll_server.ss
#
# It serves exactly two requests, then exits. Sandboxed runs have no network capability and exit
# immediately, deterministically.

# Op kinds in the pending set.
# 0 = accept on the listener, 1 = recv on a connection, 2 = send on a connection.

def response_for(request: String) -> String:
    let parts = split(request, " ")
    let path = "?"
    if len(parts) >= 2:
        path = parts[1]
    let body = "served " + path + "\n"
    let head = "HTTP/1.0 200 OK\r\n"
    head = head + "Content-Length: " + str(len(body)) + "\r\n"
    head = head + "Connection: close\r\n\r\n"
    return head + body

# Start sending a response. Ready completes the request inline (returns 1), Pending parks the
# send op. An error drops the connection without counting it served, so the loop cannot stall.
def start_send(conn: Int, resp: String, ops: List[Int], kinds: List[Int], conns: List[Int]) -> Int:
    let n = __tcp_send(conn, resp)
    let s = __status()
    if s == 0:
        __tcp_close(conn)
        return 1
    if s == 1:
        push(ops, __last_op())
        push(kinds, 2)
        push(conns, conn)
        return 0
    __tcp_close(conn)
    return 1

# Start reading a request. Ready chains straight into the response, Pending parks the recv op.
def start_read(conn: Int, ops: List[Int], kinds: List[Int], conns: List[Int]) -> Int:
    let data = __tcp_recv(conn, 4096)
    let s = __status()
    if s == 0:
        return start_send(conn, response_for(data), ops, kinds, conns)
    if s == 1:
        push(ops, __last_op())
        push(kinds, 1)
        push(conns, conn)
        return 0
    __tcp_close(conn)
    return 1

let want = 2
let listener = __tcp_listen(18081)
if __status() != 0:
    print("cannot bind: no network capability")
else:
    print("poll server on http://127.0.0.1:18081 serving 2 requests")
    let ops: List[Int] = list()
    let kinds: List[Int] = list()
    let conns: List[Int] = list()
    let served = 0
    let accepted = 0
    let accept_parked = false

    # Keep one accept outstanding while more connections are expected. A Ready accept chains
    # into its read inline and loops back to the top, so bursts of ready work drain before
    # parking in __poll.
    while served < want:
        if accepted < want:
            if not accept_parked:
                let c = __tcp_accept(listener)
                let s = __status()
                if s == 0:
                    accepted = accepted + 1
                    served = served + start_read(c, ops, kinds, conns)
                else:
                    if s == 1:
                        push(ops, __last_op())
                        push(kinds, 0)
                        push(conns, 0)
                        accept_parked = true
                    else:
                        print("accept failed")
                        served = want
                continue

        if len(ops) == 0:
            served = want
            continue

        # Park until any operation in flight completes, then dispatch on what it was. The
        # completed entry is swap-removed so the set stays dense.
        let idx = __poll(ops, 0 - 1)
        if __status() != 0:
            print("poll failed")
            served = want
        else:
            let op = ops[idx]
            let kind = kinds[idx]
            let who = conns[idx]
            let last = len(ops) - 1
            set(ops, idx, ops[last])
            set(kinds, idx, kinds[last])
            set(conns, idx, conns[last])
            pop(ops)
            pop(kinds)
            pop(conns)

            if kind == 0:
                accept_parked = false
                let c = __op_result_int(op)
                if __status() == 0:
                    accepted = accepted + 1
                    served = served + start_read(c, ops, kinds, conns)
            else:
                if kind == 1:
                    let data = __op_result_str(op)
                    if __status() == 0:
                        served = served + start_send(who, response_for(data), ops, kinds, conns)
                    else:
                        __tcp_close(who)
                        served = served + 1
                else:
                    let n = __op_result_int(op)
                    __tcp_close(who)
                    served = served + 1

    __tcp_close(listener)
    print("served", served, "requests")
