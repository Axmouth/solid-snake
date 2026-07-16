# Generic functions: one definition reused across concrete types, inferred from the arguments.

def id[T](x: T) -> T:
    return x

def second[T](a: T, b: T) -> T:
    return b

print(id(42))
print(id(1 < 2))
print(second(10, 20))
print(second(1 < 2, 2 < 1))
