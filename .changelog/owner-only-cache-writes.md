---
applies_to: ["aws-sdk-rust"]
authors: ["vcjana"]
references: []
breaking: false
new_feature: true
bug_fix: true
---
On unix, new SSO token cache and login credentials cache files are now created with owner-only
(`0o600`) permissions by the same call that creates them, and the SDK no longer changes the
permissions of an existing cache file. Set `AWS_RESTRICT_FILE_PERMISSIONS=UNRESTRICTED` to create
these files with the default permissions for your umask instead.
