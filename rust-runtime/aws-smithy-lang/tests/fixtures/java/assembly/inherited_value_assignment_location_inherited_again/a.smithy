$version: "2"
namespace ex

@mixin
structure M {
    x: String = "a"
}

@mixin
enum N {
    A = "a"
}

structure S with [M] {}

enum E with [N] {}
