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
