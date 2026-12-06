# Protocol v1 observations

- An enrolled token whose response is lost cannot be retrieved. The console holds its hash and the documented recovery requires an admin reset.
- A lost received report can cause a retry to be rejected as replay while the first execution is still running. The precedence of those reports is unspecified.
- Section 3 requires a job ID on a rejection report. A malformed payload may have no recoverable ID, and IDs inside payloads with invalid signatures are untrusted.
- Section 7 calls pause a local kill switch. Section 6 also allows a remote job to clear pause. The contract leaves local administrator precedence unspecified.
- The contract does not define the fast-poll hint field, units, lifetime, or bounds.
