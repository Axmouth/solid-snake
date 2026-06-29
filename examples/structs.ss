type Point:
    x: Int
    y: Int

type Line:
    start: Point
    end: Point

let a = Point(1, 2)
let b = Point(4, 6)
let seg = Line(a, b)

print(seg.start.x, seg.start.y)
print(seg.end.x, seg.end.y)

seg.start.x = seg.start.x + 100
print(seg.start.x)
