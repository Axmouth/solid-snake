def serve_one(conn: Connection):
    match conn.read(4096):
        case Ok(req):
            conn.write("HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nhello\n")
        case Err(e):
            print("read err")
    conn.close()

def accept_loop(server: Listener, count: Int):
    let served = 0
    while served < count:
        match server.accept():
            case Ok(conn):
                spawn serve_one(conn)
                served = served + 1
            case Err(e):
                served = count
    server.close()

match listen(18080):
    case Ok(server):
        print("serving")
        spawn accept_loop(server, 6000)
        scheduler_run()
    case Err(e):
        print("no network")
