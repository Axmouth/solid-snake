# The `str` conversion is one surface over every value. Scalars call the number-to-string builtins;
# a user type joins the surface by conforming to the `Display` protocol and providing `str(self)`.
# `str(x)` then works uniformly, so building messages reads the same for built-in and user types.

type Point(Display):
    x: Int
    y: Int

    def str(self) -> String:
        return "(" + int_to_str(self.x) + ", " + int_to_str(self.y) + ")"

print("int:   " + str(42))
print("float: " + str(3.5))
print("bool:  " + str(1 < 2))

let p = Point(3, 4)
print("point: " + str(p))
