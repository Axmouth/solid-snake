# Strings: concatenation with `+`, passing and returning them from functions, and comparison by
# content with `==`/`!=`. Run with `--no-opt` to exercise the runtime paths (otherwise constant
# expressions fold at compile time). Strings are reference counted like every other heap value.

def greet(name: String) -> String:
    return "hello " + name

let who = "world"
print(greet(who))

let a = "sol" + "id"
let b = "solid"
if a == b:
    print("equal by content")
if a != "snake":
    print("not equal")
