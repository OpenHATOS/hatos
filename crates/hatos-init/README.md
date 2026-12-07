# hatos-init

The HATOS PID 1 and system service manager. It performs core boot mounts, manages unit and target lifecycles, reaps orphaned processes, and exposes local control and readiness interfaces.

Startup policy is expressed in [config/units](../../config/units); shared unit and protocol types live in [hatos-service](../hatos-service/README.md), and operators use [hatosctl](../hatosctl/README.md). The manager is intentionally separate from the graphical session.

## Test

From the repository root, run `cargo test -p hatos-init`. For boot and service integration checks, see the [services guide](../../docs/services.md), [testing guide](../../docs/testing.md), and [project README](../../README.md).

Licensed under MIT OR Apache-2.0, as specified in the workspace manifest.
