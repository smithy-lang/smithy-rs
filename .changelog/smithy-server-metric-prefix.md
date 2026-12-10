---
applies_to: ["server"]
authors: ["wleslie"]
references: []
breaking: true
new_feature: false
bug_fix: false
---
The standard server metrics published by `aws-smithy-http-server-metrics`'s `MetricsLayer` are now
prefixed with `smithy_server_`. For example, `outstanding_requests` is now published as
`smithy_server_outstanding_requests`. Dashboards, alarms and EMF dimension sets that refer to these
metric names must be updated.
