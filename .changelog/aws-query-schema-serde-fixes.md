---
applies_to: ["client"]
authors: ["landonxjames"]
references: []
breaking: false
new_feature: false
bug_fix: true
---

Fixed six bugs in the schema-based awsQuery protocol in `aws-smithy-query`,
which no released client used:

- `AwsQueryProtocol` now reads the error code and message from the
  `<ErrorResponse><Error>` envelope. Previously every error response was
  unhandled.
- A malformed error response remains an unhandled service error, matching the
  legacy parser, rather than being returned as a response error.
- `AwsQueryProtocol` now rejects malformed or operation-mismatched success
  envelopes instead of reading unrelated XML as a successful output.
- An output with no members no longer fails when the response body is empty.
- A list with present elements that serialize no members is no longer mistaken
  for an empty list and emitted as a bare parameter.
- A list or map nested in a list or map now gets its element index, as in
  `MapOfLists.entry.1.value.member.1`. Previously the index was dropped and the
  next map key was written as a value.

`aws-smithy-xml` adds `parse_wrapped_error_metadata`, which parses the error
envelope that restXml and awsQuery share.
