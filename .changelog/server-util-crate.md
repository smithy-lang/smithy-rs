---
applies_to: ["server"]
authors: ["whitbur"]
references: ["smithy-rs#5172"]
breaking: false
new_feature: true
bug_fix: false
---
Add the `aws-smithy-http-server-util` crate for server utilities, like middleware, and re-export `AlbHealthCheckLayer` from it as `aws_smithy_http_server_util::layer::alb_health_check`. The existing `aws_smithy_http_server::layer::alb_health_check` path continues to work.
