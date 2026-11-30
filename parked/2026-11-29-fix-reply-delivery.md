# Terminal-host tests inside a PID namespace

The terminal-host survival fixtures launch owned children with a fresh environment.
Those children lose the isolated test runner’s `MUSTER_ISOLATION=off`. If the host
user bus is visible across a PID namespace, systemd can reject a scope request with
`UnixProcessIdUnknown`. The target exits before writing its expected output.
The archive test can then wait indefinitely for the missing final output.

Seven cases failed and the archive case stalled during this change’s workspace run.
All eight passed individually with the host user bus hidden inside a private mount
namespace. A follow-up should preserve test isolation in the fixture children and
surface an early target exit in the archive test.
