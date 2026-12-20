# Security policy

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub private vulnerability
reporting: open the repository's **Security** tab and choose **Report a
vulnerability**. Do not open a public issue or pull request for a security
problem.

Include what you ran, what you expected, what happened, and the version
(`rattle-lsp version`). A workspace or file that triggers the problem is the
most useful thing to attach.

## Supported versions

Only the latest release (and the current `main`) receives security fixes.

## Scope

rattle-lsp reads the `.rt`, `.rs`, `.antt` and `BUILD.bazel` files of a
workspace. It starts no other program and opens no network connection. In
scope: a workspace's own files (their contents, names and symbolic links)
making rattle-lsp

- start a program,
- open a network connection,
- write any file other than through `rattle-lsp rename --apply`, or write
  outside the workspace roots with it,
- crash or hang the server.
