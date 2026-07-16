# Methods live in the type body and can call one another through self. `extend` adds more later.

type Point:
    x: Int
    y: Int

    def sum(self) -> Int:
        return self.x + self.y

    def shifted(self, d: Int) -> Int:
        return self.sum() + d

extend Point:
    def doubled(self) -> Int:
        return self.sum() + self.sum()

let p = Point(3, 4)
print("sum:", p.sum())
print("shifted:", p.shifted(10))
print("doubled:", p.doubled())
