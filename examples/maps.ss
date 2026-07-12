# Hash maps with string keys. `map()` builds an empty map (its key and value types come from the
# annotation), `set` inserts or updates, `m[k]` reads, `has` tests membership, and `len` counts.
# Keys and values are reference counted, so a map of strings frees them all when it goes.

let ages: Map[String, Int] = map()
set(ages, "alice", 30)
set(ages, "bob", 25)
set(ages, "alice", 31)

print("count: " + str(len(ages)))
print("alice: " + str(ages["alice"]))
print("bob:   " + str(ages["bob"]))

if has(ages, "alice"):
    print("alice is known")
if has(ages, "carol"):
    print("carol is known")
print("carol unknown")

# A map of strings.
let capital: Map[String, String] = map()
set(capital, "france", "paris")
set(capital, "japan", "tokyo")
print(capital["france"] + " and " + capital["japan"])
