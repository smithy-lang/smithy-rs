---
applies_to: ["client", "server", "aws-sdk-rust"]
authors: ["marcbrooker"]
references: ["smithy-rs#5144"]
breaking: false
new_feature: false
bug_fix: false
---
Speed up XML decoding in `aws-smithy-xml`. Plain elements, text and the end of the root element are now scanned directly from the bytes. Documents with comments, CDATA, attributes below the root, prefixed or non-ASCII names, invalid characters or any error fall back to `xmlparser`. They produce the same tokens and errors as before, but tokenizing them takes roughly 20–30% longer than before. Character data is read in a single pass using a byte-class table.
