---
applies_to: ["client"]
authors: ["landonxjames"]
references: []
breaking: false
new_feature: false
bug_fix: true
---

Fixed three bugs in the schema-based awsQuery protocol in `aws-smithy-query`,
which no released client used:

- `AwsQueryProtocol` now reads the error code and message from the
  `<ErrorResponse><Error>` envelope. Previously every error response was
  unhandled.
- An output with no members no longer fails when the response body is empty.
- A list or map nested in a list or map now gets its element index, as in
  `MapOfLists.entry.1.value.member.1`. Previously the index was dropped and the
  next map key was written as a value.

`aws-smithy-xml` adds `parse_wrapped_error_metadata`, which parses the error
envelope that restXml and awsQuery share.
