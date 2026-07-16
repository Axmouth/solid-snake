# Protocols and generics: one `describe` works for any type that conforms to Shape.

protocol Shape:
    def area(self) -> Int

type Square(Shape):
    side: Int

    def area(self) -> Int:
        return self.side * self.side

type Rect(Shape):
    w: Int
    h: Int

    def area(self) -> Int:
        return self.w * self.h

# Bounded generic: T must conform to Shape, so the body can call area on it. Compiled per concrete
# type (monomorphized), with no runtime dispatch.
def describe[T: Shape](s: T) -> Int:
    return s.area()

let sq = Square(4)
let r = Rect(3, 5)
print("square area:", describe(sq))
print("rect area:", describe(r))
