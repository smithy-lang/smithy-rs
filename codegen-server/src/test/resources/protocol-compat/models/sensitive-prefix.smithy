$version: "2"

// Compilation probe for a sensitive prefix-header map. The generated crate is checked with
// warnings denied, and both implementations must compile.

namespace compat.compileprobe
use aws.protocols#restJson1
@restJson1
service Audit { version: "1", operations: [Probe] }
@http(method: "GET", uri: "/probe")
operation Probe { output := { @httpPrefixHeaders("x-meta-") values: Secrets } }
@sensitive string Secret
map Secrets { key: Secret, value: Secret }
