# Growable lists. `list(array)` builds a list from an array literal; `push` appends (growing the
# backing storage as needed), `set` overwrites an element, and `pop` removes and returns the last.
# Indexing, len, and reference counting work like arrays, and a reference element is owned by the
# list, which frees everything when it goes.

let xs = list([1, 2, 3])
print("len:", len(xs))

push(xs, 4)
push(xs, 5)
print("len:", len(xs))

set(xs, 0, 10)
let last = pop(xs)
print("popped:", last)
print("first:", xs[0])

let total = 0
for v in xs:
    total = total + v
print("sum:", total)

# Building a list incrementally from a single element.
let words = list(["hello"])
push(words, "growable")
push(words, "world")
for w in words:
    print(w)
