# Growable lists. `list(array)` builds a list from an array literal; `push` appends, growing the
# backing storage as needed. Indexing, len, and reference counting work like arrays, and pushing a
# reference element transfers ownership to the list, which frees everything when it goes.

let xs = list([1, 2, 3])
print("len:", len(xs))

push(xs, 4)
push(xs, 5)
print("len:", len(xs))

let total = 0
let i = 0
while i < len(xs):
    total = total + xs[i]
    i = i + 1
print("sum:", total)

# Building a list incrementally from a single element.
let words = list(["hello"])
push(words, "growable")
push(words, "world")
print(words[0], words[1], words[2])
