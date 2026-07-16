# Error handling with Result, Option, match, and the ? operator. Fallible functions return values
# rather than trapping, and ? propagates errors so the happy path reads top to bottom.

# Parse the decimal digit at index i, or an error.
def digit_at(s: String, i: Int) -> Result[Int, Error]:
    if i >= len(s):
        return Err(NotFound)
    let b = byte_at(s, i)
    if b < 48 or b > 57:
        return Err(Invalid(substring(s, i, i + 1)))
    return Ok(b - 48)

# Add the first two digits. Each ? returns early on an error, so no error checking clutters the body.
def sum_first_two(s: String) -> Result[Int, Error]:
    let a = digit_at(s, 0)?
    let b = digit_at(s, 1)?
    return Ok(a + b)

# Turn a result into a message, matching on the error kind.
def describe(r: Result[Int, Error]) -> String:
    return match r:
        case Ok(n): "sum = " + str(n)
        case Err(e): match e:
            case NotFound: "error: ran out of input"
            case PermissionDenied: "error: not allowed"
            case Invalid(c): "error: '" + c + "' is not a digit"

print(describe(sum_first_two("34")))
print(describe(sum_first_two("7")))
print(describe(sum_first_two("2x")))

# Option for a value that may be absent, with unwrap_or for a default.
def find_space(s: String) -> Option[Int]:
    let i = 0
    while i < len(s):
        if byte_at(s, i) == 32:
            return Some(i)
        i = i + 1
    return None

print(find_space("a b").unwrap_or(0 - 1))
print(find_space("abc").unwrap_or(0 - 1))
