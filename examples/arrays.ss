# Arrays: a literal, indexing, and len. Elements are reference counted like everything else, so an
# array of objects frees them when the array goes away. Out-of-bounds indexing traps rather than
# reading wild memory.

let nums = [10, 20, 30, 40]
print("count:", len(nums))
print("first:", nums[0])
print("last:", nums[3])

let total = 0
for n in nums:
    total = total + n
print("sum:", total)

# Arrays of strings work the same way.
let words = ["solid", "snake"]
for w in words:
    print(w)
