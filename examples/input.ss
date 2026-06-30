# Reads two integers from standard input and prints their sum. The values come from input, so they
# are not constant-folded: the arithmetic runs at runtime. Pipe input in when running, for example:
#   printf '20\n22\n' | solid-snake-compiler examples/input.ss

let a = read_int()
let b = read_int()
print("sum:", a + b)
