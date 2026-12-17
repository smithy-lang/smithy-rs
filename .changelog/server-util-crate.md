---
applies_to: ["server"]
authors: ["whitbur"]
references: ["smithy-rs#5172"]
breaking: false
new_feature: true
bug_fix: false
---
Add the `aws-smithy-http-server-util` crate for server utilities, like middleware, and move `AlbHealthCheckLayer` into it as `aws_smithy_http_server_util::layer::alb_health_check`. The `AlbHealthCheckLayer`, `AlbHealthCheckService` and `AlbHealthCheckFuture` types in `aws_smithy_http_server::layer::alb_health_check` are deprecated and will be removed in a future release.
