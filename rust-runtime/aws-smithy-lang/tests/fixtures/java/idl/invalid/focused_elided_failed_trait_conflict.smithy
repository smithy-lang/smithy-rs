$version: "2"
namespace ex

// The written traits of a member whose target cannot be elided are still checked.
structure S {
    @default("a")
    @default("b")
    $x
}

resource R {
    identifiers: { id: String }
}

structure T for R {
    @documentation("a")
    @documentation("b")
    $x
}
