# A small Lisp interpreter, written in Solid Snake. It parses and evaluates the `program` string
# below: no input needed, so it runs the same in the CLI and the browser demo. Three languages
# deep, a Lisp running on a language running on a VM.
#
# Supported: integers, `+ - * = <`, `if`, `define` for named recursive functions, and calls. The
# classic factorial and Fibonacci are defined in Lisp and run at the bottom.

# An S-expression: a number, a symbol, or a parenthesized list of sub-expressions.
enum Expr:
    Num(Int)
    Sym(String)
    SList(List[Expr])

# A user-defined function: its parameter names and its body expression.
type Func:
    params: List[String]
    body: Expr

# Split the source into tokens, with parentheses as their own tokens. Built through a string
# buffer (the growable builder), padding each paren with spaces, then splitting on whitespace.
def tokenize(src: String) -> List[String]:
    let spaced = str_buf()
    let i = 0
    while i < len(src):
        let b = byte_at(src, i)
        if b == 40:
            buf_push(spaced, " ( ")
        elif b == 41:
            buf_push(spaced, " ) ")
        else:
            buf_push_byte(spaced, b)
        i = i + 1
    let toks: List[String] = list()
    for t in split(buf_to_str(spaced), " "):
        if len(t) > 0:
            push(toks, t)
    return toks

# Whether a token is an integer literal (an optional leading minus, then digits).
def is_number(t: String) -> Bool:
    if len(t) == 0:
        return false
    let start = 0
    if byte_at(t, 0) == 45:
        if len(t) == 1:
            return false
        start = 1
    let i = start
    while i < len(t):
        let b = byte_at(t, i)
        if b < 48 or b > 57:
            return false
        i = i + 1
    return true

# A cursor over the token list, so the recursive parser can advance a shared position.
type Reader:
    toks: List[String]
    pos: Int

    def peek(self) -> String:
        if self.pos < len(self.toks):
            return self.toks[self.pos]
        return ""

    def advance(self) -> String:
        let t = self.peek()
        self.pos = self.pos + 1
        return t

    def done(self) -> Bool:
        return self.pos >= len(self.toks)

# Parse one S-expression from the reader. A `(` opens a list until the matching `)`, and
# anything else is an atom, a number or a symbol.
def parse(r: Reader) -> Expr:
    let t = r.advance()
    if t == "(":
        let items: List[Expr] = list()
        while r.peek() != ")" and not r.done():
            push(items, parse(r))
        r.advance()
        return SList(items)
    if is_number(t):
        return Num(str_to_int(t))
    return Sym(t)

# The symbol name of an expression, or "" if it is not a symbol.
def sym_name(e: Expr) -> String:
    match e:
        case Sym(s):
            return s
        case Num(n):
            return ""
        case SList(items):
            return ""
    return ""

# Evaluate an expression under the function table and the current variable bindings. Uses `match`
# as a statement with a return in each arm (a block match-arm in value position is Bug 13).
def eval(e: Expr, funcs: Map[String, Func], vars: Map[String, Int]) -> Int:
    match e:
        case Num(n):
            return n
        case Sym(s):
            if has(vars, s):
                return vars[s]
            return 0
        case SList(items):
            return apply_form(items, funcs, vars)
    return 0

# Evaluate a compound form: a special form (`if`, `define`) or an operator or function call.
def apply_form(items: List[Expr], funcs: Map[String, Func], vars: Map[String, Int]) -> Int:
    if len(items) == 0:
        return 0
    let op = sym_name(items[0])

    if op == "if":
        let c = eval(items[1], funcs, vars)
        if c != 0:
            return eval(items[2], funcs, vars)
        return eval(items[3], funcs, vars)

    if op == "define":
        # (define (name p1 p2 ...) body)
        let sig = items[1]
        match sig:
            case SList(parts):
                let name = sym_name(parts[0])
                let params: List[String] = list()
                let i = 1
                while i < len(parts):
                    push(params, sym_name(parts[i]))
                    i = i + 1
                set(funcs, name, Func(params, items[2]))
            case Num(n):
                print("define: bad signature")
            case Sym(s):
                print("define: bad signature")
        return 0

    if op == "+":
        return eval(items[1], funcs, vars) + eval(items[2], funcs, vars)
    if op == "-":
        return eval(items[1], funcs, vars) - eval(items[2], funcs, vars)
    if op == "*":
        return eval(items[1], funcs, vars) * eval(items[2], funcs, vars)
    if op == "=":
        if eval(items[1], funcs, vars) == eval(items[2], funcs, vars):
            return 1
        return 0
    if op == "<":
        if eval(items[1], funcs, vars) < eval(items[2], funcs, vars):
            return 1
        return 0

    # A call to a user function: bind arguments to parameters in a fresh scope, evaluate the body.
    if has(funcs, op):
        let f = funcs[op]
        let local: Map[String, Int] = map()
        let i = 0
        while i < len(f.params):
            set(local, f.params[i], eval(items[i + 1], funcs, vars))
            i = i + 1
        return eval(f.body, funcs, local)

    print("unknown form: " + op)
    return 0

# Run a whole program: parse every top-level form, evaluate each in order (defines register
# functions, expressions compute), and print the value of each non-define form.
def run_program(src: String):
    let r = Reader(tokenize(src), 0)
    let funcs: Map[String, Func] = map()
    let vars: Map[String, Int] = map()
    while not r.done():
        let form = parse(r)
        let value = eval(form, funcs, vars)
        if sym_name_of_head(form) != "define":
            print(value)

# The head symbol of a form, to skip printing `define`'s result. Non-lists have no head.
def sym_name_of_head(e: Expr) -> String:
    match e:
        case SList(items):
            if len(items) > 0:
                return sym_name(items[0])
            return ""
        case Num(n):
            return ""
        case Sym(s):
            return ""
    return ""

let program = "(define (fact n) (if (< n 2) 1 (* n (fact (- n 1))))) (define (fib n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2))))) (fact 6) (fib 10) (fact 10)"
run_program(program)
