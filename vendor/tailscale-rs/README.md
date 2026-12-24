# Embedded Tailscale

These are the library sources, manifests and referenced targets of `tailscale`, `ts_runtime` and `ts_control` from [tailscale-rs v0.8.1](https://github.com/tailscale/tailscale-rs/tree/v0.8.1) on crates.io. The other crates come from the registry. Keep the BSD license and patent grant with these sources.

`Device::peers()` asks the runtime's peer tracker for a read-only snapshot. `ts_control::Node` also retains `user` and `sharer` from the network map. The editor decides which nodes to contact. No transport or registration code changes here.

`Env::ask` propagates registry shutdown as `ActorGone`. Only a live registry can report that the target actor is missing and worth waiting for. Unwrapping a send failure as a handler error panicked during shutdown.

On upgrade, compare each `src` tree with the published crate and remove changes covered upstream. Check same-owner discovery in both directions on Linux and verify Windows ARM64 before shipping.
