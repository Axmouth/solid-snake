# The prelude: library code available to every program, written in Solid Snake itself. Only the
# syntax that uses it (such as `for`) is compiler-side; the behavior lives here as normal code.

# The native primitive layer. Each declaration binds a name to an intrinsic the compile target
# implements: the `...` body means the implementation lives out of band, and the symbol (the
# argument, defaulting to the declared name) is the ABI the target provides. The signature here is
# the single visible truth for the binding; the compiler checks it against the intrinsic.
# Everything below this block is ordinary language code over these primitives.

# Read one line from the program's input.
@intrinsic.builtin
def read_line() -> String:
    ...

# Low-level number-to-string conversions returning a fresh string. The `str` overloads call these.
@intrinsic.builtin
def int_to_str(x: Int) -> String:
    ...

@intrinsic.builtin
def float_to_str(x: Float) -> String:
    ...

@intrinsic.builtin
def bool_to_str(x: Bool) -> String:
    ...

# The raw output primitives: `print` desugars to these over `str`.
@intrinsic.builtin
def write_str(s: String):
    ...

@intrinsic.builtin
def write_byte(b: Int):
    ...

# String primitives; higher string operations are built on these below.
@intrinsic.builtin
def byte_at(s: String, i: Int) -> Int:
    ...

@intrinsic.builtin
def substring(s: String, start: Int, stop: Int) -> String:
    ...

# The fallible-builtin convention: a fallible intrinsic sets a status (0 ok, 2+ an error code) that
# `__status()` reads, and a wrapper turns the pair into a Result. `parse_int` below is the pattern.
@intrinsic.builtin("parse_int")
def __parse_int(s: String) -> Int:
    ...

@intrinsic.builtin("status")
def __status() -> Int:
    ...

# Whole-file primitives through the host filesystem capability. Both are fallible: the status
# distinguishes not-found (2), permission-denied (3), and other failures (4), and the wrappers
# below map those to Error variants. Streaming and seeking are deferred until something needs them.
@intrinsic.builtin("file_read")
def __file_read(path: String) -> String:
    ...

@intrinsic.builtin("file_write")
def __file_write(path: String, contents: String) -> Int:
    ...

# Total, so it binds directly under its public name with no wrapper.
@intrinsic.builtin("file_exists")
def file_exists(path: String) -> Bool:
    ...

# An iterator yields a sequence of values. `for x in e` calls `e.iter()` for a fresh iterator, then
# loops on `has_next`/`next`. The element type is Int for now, pending generic protocols.
protocol Iterator:
    def has_next(self) -> Bool
    def next(self) -> Int

type Range(Iterator):
    cur: Int
    stop: Int

    def iter(self) -> Range:
        return Range(self.cur, self.stop)

    def has_next(self) -> Bool:
        return self.cur < self.stop

    def next(self) -> Int:
        let value = self.cur
        self.cur = self.cur + 1
        return value

def range(n: Int) -> Range:
    return Range(0, n)

def range(start: Int, stop: Int) -> Range:
    return Range(start, stop)

# The `str` conversion: one surface over every value. The scalar overloads call the low-level
# number-to-string builtins; a user type joins the surface by conforming to `Display` and providing
# its own `str(self)`. `str(x)` on such a type routes through the generic overload to `x.str()`, so
# the same call works for built-in and user types alike.
protocol Display:
    def str(self) -> String

def str(x: Int) -> String:
    return int_to_str(x)

def str(x: Float) -> String:
    return float_to_str(x)

def str(x: Bool) -> String:
    return bool_to_str(x)

def str(x: String) -> String:
    return x

def str[T: Display](x: T) -> String:
    return x.str()

# Iterators over the built-in collections, parameterized by element type. `for x in arr` and
# `for x in xs` construct these, then loop on has_next/next like any other iterator, so iteration
# over arrays and lists goes through the same protocol as user iterators.
type ArrayIter[T]:
    seq: Array[T]
    idx: Int

    def has_next(self) -> Bool:
        return self.idx < len(self.seq)

    def next(self) -> T:
        let value = self.seq[self.idx]
        self.idx = self.idx + 1
        return value

type ListIter[T]:
    seq: List[T]
    idx: Int

    def has_next(self) -> Bool:
        return self.idx < len(self.seq)

    def next(self) -> T:
        let value = self.seq[self.idx]
        self.idx = self.idx + 1
        return value

# String processing, over the `byte_at`, `substring`, and `len` primitives: the tools for parsing
# text such as an HTTP request or a config file.

# The one-character string at index `i`.
def char_at(s: String, i: Int) -> String:
    return substring(s, i, i + 1)

# Parse a decimal integer, honoring a leading `-`. Non-digit characters are skipped.
def str_to_int(s: String) -> Int:
    let sign = 1
    let i = 0
    if len(s) > 0:
        if byte_at(s, 0) == 45:
            sign = 0 - 1
            i = 1
    let result = 0
    while i < len(s):
        let b = byte_at(s, i)
        if b >= 48 and b <= 57:
            result = result * 10 + b - 48
        i = i + 1
    return sign * result

# Whether `s` begins with `prefix`.
def starts_with(s: String, prefix: String) -> Bool:
    let result = false
    if len(prefix) <= len(s):
        result = substring(s, 0, len(prefix)) == prefix
    return result

# The index of the first occurrence of the one-character `c`, or -1 if absent.
def index_of(s: String, c: String) -> Int:
    let found = 0 - 1
    let i = 0
    while i < len(s):
        if char_at(s, i) == c:
            if found < 0:
                found = i
        i = i + 1
    return found

# Split `s` on each occurrence of the one-character separator `sep`, returning the pieces.
def split(s: String, sep: String) -> List[String]:
    let parts: List[String] = list()
    let start = 0
    let i = 0
    while i < len(s):
        if char_at(s, i) == sep:
            push(parts, substring(s, start, i))
            start = i + 1
        i = i + 1
    push(parts, substring(s, start, len(s)))
    return parts

# Read one line of input and parse it as an integer.
def read_int() -> Int:
    return str_to_int(read_line())

# Errors-as-values. `Option[T]` is a value that may be absent; `Result[T, E]` is a value or an error.
# Fallible operations return these instead of trapping, so a program recovers rather than aborting.
# `Error` is the standard error type: a small set of failure kinds a library can return and a caller
# can match on.

enum Option[T]:
    Some(T)
    None

    def is_some(self) -> Bool:
        return match self:
            case Some(v): true
            case None: false

    def is_none(self) -> Bool:
        return match self:
            case Some(v): false
            case None: true

    # The contained value, or `fallback` when absent.
    def unwrap_or(self, fallback: T) -> T:
        return match self:
            case Some(v): v
            case None: fallback

enum Result[T, E]:
    Ok(T)
    Err(E)

    def is_ok(self) -> Bool:
        return match self:
            case Ok(v): true
            case Err(e): false

    def is_err(self) -> Bool:
        return match self:
            case Ok(v): false
            case Err(e): true

    # The success value, or `fallback` when this is an error.
    def unwrap_or(self, fallback: T) -> T:
        return match self:
            case Ok(v): v
            case Err(e): fallback

enum Error:
    NotFound
    PermissionDenied
    Invalid(String)

# Parse a decimal integer, failing (rather than returning garbage like the unchecked `str_to_int`)
# when the input is not a valid integer. The first user of the fallible-builtin convention: the native
# `__parse_int` sets a recoverable status that `__status()` reads, and this wrapper turns it into a
# Result. Fallible file and network builtins will follow the same shape.
def parse_int(s: String) -> Result[Int, Error]:
    let value = __parse_int(s)
    if __status() == 0:
        return Ok(value)
    return Err(Invalid(s))

# The status an I/O primitive just set, as an Error. Shared by the file wrappers below and by the
# network wrappers to come, so the code-to-variant mapping lives in one place.
def io_error(context: String) -> Error:
    let s = __status()
    if s == 2:
        return NotFound
    if s == 3:
        return PermissionDenied
    return Invalid(context)

# Read a whole file into a string, or say why it could not be read.
def read_file(path: String) -> Result[String, Error]:
    let contents = __file_read(path)
    if __status() == 0:
        return Ok(contents)
    return Err(io_error(path))

# Replace a file's contents, returning the byte count written.
def write_file(path: String, contents: String) -> Result[Int, Error]:
    let written = __file_write(path, contents)
    if __status() == 0:
        return Ok(written)
    return Err(io_error(path))
