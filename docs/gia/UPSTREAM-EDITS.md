# Changes to upstream files

- Cargo.toml registers libs/gia_mgmt so Cargo can run the offline verification suite by package name.
- Cargo.lock records the workspace package with dependency versions already present in the lock.

Existing RustDesk and Flutter runtime paths have no hooks in this change.
