# Imports another std module, pinning transitive resolution: importing this module alone must
# make std.testmod's declarations available too (flat v1 namespace), included exactly once even
# when the program also imports std.testmod directly (the diamond case).

import std.testmod

def testmod_quad(x: Int) -> Int:
    return testmod_double(testmod_double(x))
