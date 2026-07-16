# The Delete protocol: `delete` runs automatically when an object is reclaimed (reference count
# zero), never called by hand. Here each Connection is freed at the end of the loop body.

type Connection(Delete):
    id: Int

    def delete(self):
        print("closing connection", self.id)

let i = 1
while i < 4:
    let c = Connection(i)
    print("opened connection", c.id)
    i = i + 1

print("done")
