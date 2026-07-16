def classify(n: Int) -> Int:
    if n < 0:
        return 0 - 1
    elif n == 0:
        return 0
    return 1

print(classify(0 - 5))
print(classify(0))
print(classify(42))

let total = 0
let i = 1
while i < 6:
    total = total + i
    i = i + 1
print(total)

let ok = 3 > 2
print(ok, not ok)
