# Heartbeat process identity

Source inspection only. In the desktop server path, core_main dispatches to start_server in src/server.rs. RendezvousMediator::start_all starts HTTP sync in src/rendezvous_mediator.rs. The sync channel in src/hbbs_http/sync.rs also initializes lazily. Reaching the sync module alone does not establish process identity.

- Windows installed service launches a session-specific --server through launch_server and launch_privileged_process in src/platform/windows.rs, using the winlogon token path. This server normally runs as LocalSystem. A manually launched instance may have a different token.
- macOS installs a system LaunchDaemon and a separate LaunchAgent. The --server argument belongs to src/platform/privileges_scripts/agent.plist. The LaunchAgent runs as the logged-in user.
- Linux starts a system service from res/rustdesk.service. In src/platform/linux.rs, try_start_server_ either runs the server as the selected desktop user or starts a child with inherited credentials. Heartbeats can therefore originate from a user server or a root server.

No live process identity was measured in this work.
