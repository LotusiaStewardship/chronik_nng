# Security Policy

## Reporting a vulnerability

Report vulnerabilities privately through GitHub Security Advisories:

1. Open the Security tab of this repository.
2. Choose "Report a vulnerability".
3. Describe the finding and include a proof of concept when you have one.

Do not open a public issue for a vulnerability. Public disclosure before a fix
is a coordinated-disclosure failure.

## Private report vs public issue

This is a public chain-indexer. Keep node and infrastructure details out of
public issues.

- Private report: proofs of concept, node addresses, configuration excerpts
  (`chronik.conf` carries `bitcoind_rpc.rpc_pass`), log files, and database
  paths.
- Public issue: confirmed behavior descriptions that contain no credentials,
  paths, or exploit details; feature requests and ordinary bugs.

## What to expect

- Reports are triaged by the maintainer (`@maff1989`), with an acknowledgment
  within 5 business days.
- A fix ships through the normal release process. The reporter is credited
  unless they ask otherwise.

## Scope

Findings that corrupt or falsify the index (wrong UTXO or script history,
incorrect SLP token stats or validity, broken split-marker handling), crash
or hang the indexer, or expose the HTTP/WebSocket API or node RPC credentials
are treated as high severity. Findings in documentation, examples, or
tooling are welcome through ordinary issues.
