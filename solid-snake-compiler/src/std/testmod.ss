# A minimal standard module used by the module-system tests. It exists so import resolution,
# inclusion, and collision behavior are pinned by fixtures that never need to change when real
# std modules evolve.

def testmod_double(x: Int) -> Int:
    return x * 2

type TestmodBox:
    value: Int

    def doubled(self) -> Int:
        return testmod_double(self.value)
