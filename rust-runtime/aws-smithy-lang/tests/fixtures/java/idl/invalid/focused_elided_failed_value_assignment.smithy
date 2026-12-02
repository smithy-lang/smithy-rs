$version: "2"
namespace ex

// The value assignment of a member whose target cannot be elided is never applied, so it does
// not conflict with a written @default.
structure S {
    @default("b")
    $x = "a"
}
