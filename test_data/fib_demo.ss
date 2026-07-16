def fib(n: Int) -> Int:
    if n < 2:
        return n
    return fib(n - 1) + fib(n - 2)

let i = 1
while i < 16:
    print(fib(i))
    i = i + 1
