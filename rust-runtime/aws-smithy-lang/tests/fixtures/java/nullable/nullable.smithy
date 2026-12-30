$version: "2"

namespace ex

service Service {
    operations: [Operation]
}

operation Operation {
    input := {
        @required
        required: String

        defaulted: Integer = 1

        plain: String

        @required
        @clientOptional
        requiredClientOptional: String

        zero: Integer = 0
    }

    output := {
        @required
        required: String

        defaulted: Integer = 1

        plain: String

        @required
        @clientOptional
        requiredClientOptional: String

        zero: Integer = 0
    }
}

/// Traits that decide nullability, alone and together.
structure Traits {
    plain: String

    @required
    required: String

    defaulted: String = "a"

    @required
    requiredDefaulted: String = "a"

    @default(null)
    nullDefault: String

    @required
    @default(null)
    requiredNullDefault: String

    @clientOptional
    clientOptional: String

    @required
    @clientOptional
    requiredClientOptional: String

    @clientOptional
    clientOptionalDefaulted: Integer = 0

    @addedDefault
    addedDefault: Integer = 0

    @addedDefault
    @required
    requiredAddedDefault: Integer = 0
}

/// Smithy IDL 1.0 zero values, and defaults that are not zero values.
structure ZeroValues {
    booleanFalse: Boolean = false
    booleanTrue: Boolean = true
    byteZero: Byte = 0
    shortZero: Short = 0
    integerZero: Integer = 0
    integerOne: Integer = 1
    integerNegative: Integer = -1
    longZero: Long = 0
    floatZero: Float = 0
    floatZeroPointZero: Float = 0.0
    floatHalf: Float = 0.5
    doubleZero: Double = 0
    bigIntegerZero: BigInteger = 0
    bigDecimalZero: BigDecimal = 0
    intEnumZero: Code = 0
    intEnumOne: Code = 1
    enumDefault: Color = "RED"
    stringEmpty: String = ""
    blobEmpty: Blob = ""
    timestampZero: Timestamp = 0
    listEmpty: Strings = []
    mapEmpty: StringMap = {}
    documentNull: Document = null
    documentObject: Document = {}

    @required
    requiredIntegerNoDefault: Integer

    plainInteger: Integer

    plainBoolean: Boolean
}

/// Members whose targets cannot have a default.
structure Aggregates {
    @required
    requiredStructure: Traits

    @required
    requiredUnion: Choice

    structure: Traits

    @required
    requiredList: Strings
}

structure WithMixin with [Mixin] {
    own: String
}

@mixin
structure Mixin {
    @required
    inherited: String

    @clientOptional
    @required
    inheritedClientOptional: String
}

union Choice {
    a: String
    b: Integer
}

list Strings {
    member: String
}

@sparse
list SparseStrings {
    member: String
}

map StringMap {
    key: String
    value: String
}

@sparse
map SparseStringMap {
    key: String
    value: String
}

intEnum Code {
    ZERO = 0
    ONE = 1
}

enum Color {
    RED
    GREEN
}
