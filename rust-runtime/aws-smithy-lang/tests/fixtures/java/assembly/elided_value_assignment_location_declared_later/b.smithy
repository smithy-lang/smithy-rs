$version: "2"
namespace ex

// Equal to the definition in a.smithy, which provides the locations as the later one, although
// it declares the member instead of eliding it.
structure S with [M] {
    x: String = "a"
}
