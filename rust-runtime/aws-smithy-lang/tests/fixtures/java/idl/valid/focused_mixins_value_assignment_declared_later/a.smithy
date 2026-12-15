$version: "2"
namespace ex

@mixin
structure M {
    x: String = "a"
}

structure S with [M] {}

@mixin
enum N {
    A = "a"
}

enum E with [N] {}
