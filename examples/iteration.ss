# Iteration. `for` is the only compiler-side piece: it desugars to iter/has_next/next method calls.
# `range` and the `Iterator` protocol live in the prelude (library code), and any type that provides
# those methods is iterable, including your own.

for i in range(5):
    print(i)

let total = 0
for j in range(10):
    total = total + j
print("sum 0..9:", total)

# A user-defined iterator: `for` works on it exactly like a range, because it implements the same
# protocol. No compiler changes needed.
type Countdown(Iterator[Int]):
    n: Int

    def iter(self) -> Countdown:
        return Countdown(self.n)

    def has_next(self) -> Bool:
        return self.n > 0

    def next(self) -> Int:
        self.n = self.n - 1
        return self.n + 1

for x in Countdown(3):
    print("liftoff in", x)
