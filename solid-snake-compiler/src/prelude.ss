# The prelude: library code available to every program, written in Solid Snake itself. Only the
# syntax that uses it (such as `for`) is compiler-side; the behavior lives here as normal code.

# An iterator yields a sequence of values. `for x in e` calls `e.iter()` for a fresh iterator, then
# loops on `has_next`/`next`. The element type is Int for now, pending generic protocols.
protocol Iterator:
    fn has_next(self) -> Bool
    fn next(self) -> Int

type Range(Iterator):
    cur: Int
    stop: Int

    fn iter(self) -> Range:
        return Range(self.cur, self.stop)

    fn has_next(self) -> Bool:
        return self.cur < self.stop

    fn next(self) -> Int:
        let value = self.cur
        self.cur = self.cur + 1
        return value

fn range(n: Int) -> Range:
    return Range(0, n)

fn range(start: Int, stop: Int) -> Range:
    return Range(start, stop)

# The `str` conversion: one surface over every value. The scalar overloads call the low-level
# number-to-string builtins; a user type joins the surface by conforming to `Display` and providing
# its own `str(self)`. `str(x)` on such a type routes through the generic overload to `x.str()`, so
# the same call works for built-in and user types alike.
protocol Display:
    fn str(self) -> String

fn str(x: Int) -> String:
    return int_to_str(x)

fn str(x: Float) -> String:
    return float_to_str(x)

fn str(x: Bool) -> String:
    return bool_to_str(x)

fn str(x: String) -> String:
    return x

fn str[T: Display](x: T) -> String:
    return x.str()

# Iterators over the built-in collections, parameterized by element type. `for x in arr` and
# `for x in xs` construct these, then loop on has_next/next like any other iterator, so iteration
# over arrays and lists goes through the same protocol as user iterators.
type ArrayIter[T]:
    seq: Array[T]
    idx: Int

    fn has_next(self) -> Bool:
        return self.idx < len(self.seq)

    fn next(self) -> T:
        let value = self.seq[self.idx]
        self.idx = self.idx + 1
        return value

type ListIter[T]:
    seq: List[T]
    idx: Int

    fn has_next(self) -> Bool:
        return self.idx < len(self.seq)

    fn next(self) -> T:
        let value = self.seq[self.idx]
        self.idx = self.idx + 1
        return value
