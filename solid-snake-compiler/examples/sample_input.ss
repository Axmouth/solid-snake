# The oldest sample in the repo, kept from the early parser days and converted to a runnable
# program: constant folding on the initializer, a while loop, and string concatenation.
let x = 1 + 0 + 2 + 3 - 15 / 3
let s = "dddf" + "dffd"

while x < 10:
    x = 2 + x - 1
    s = s + "dd"

print(x)
print(s)
