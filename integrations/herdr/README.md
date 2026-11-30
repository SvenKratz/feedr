# Herdr clipboard bridge

Stock Herdr doesn't expose selection-copy events. These patches add the bridge to Herdr's own copy action for local terminal sessions on macOS and Linux. Use the patch for your Herdr version. The bridge uses the source pane's public ID so it works with split panes and keeps normal clipboard copying available even when Feedr is offline.

From a Feedr checkout, build Feedr and a separate Herdr executable. The script reads a Herdr checkout and produces a patched executable under Feedr's `target/`. Herdr v0.8.2 builds with Zig 0.15.2 and v0.9.5 builds with Zig 0.16.0. Put the matching `zig` on PATH or set `ZIG` to its absolute path. For current macOS SDKs, use v0.9.5.

```sh
cargo build --locked
git clone https://github.com/herdrdev/herdr.git ref/herdr
bash integrations/herdr/build-clipboard.sh v0.9.5
```

If the Herdr checkout already exists, skip cloning. The script accepts an alternate checkout path as its second argument.

To try the two builds together, run these commands in a terminal outside Herdr. They start Feedr with a temporary history and open a separate named Herdr session. Select text in the Herdr pane and look for the **Clipboard** card in Feedr. Herdr's default `ui.copy_on_select` copies on mouse release.

```sh
export FEEDR_DATA_DIR="$(mktemp -d /tmp/feedr-clipboard.XXXXXXXX)"
target/debug/feedr gui &
target/herdr-clipboard/v0.9.5/herdr --session "feedr-clipboard-demo-$$"
```

For everyday use, launch the patched Herdr client for v0.9.5 or use the patched server to start your v0.8.2 session. If you use a custom Feedr data directory, set the same absolute `FEEDR_DATA_DIR` for both programs. To test with an existing history, stop its older Feedr broker and run `target/debug/feedr serve` in a separate terminal before opening the new GUI. For nonstandard Herdr API sockets, add the socket to Feedr with `feedr connect /absolute/path/herdr.sock`.

Run the integration smoke test with synthetic split panes and a mocked system clipboard.

```sh
python3 scripts/clipboard-smoke.py target/debug/feedr target/herdr-clipboard/v0.9.5/herdr
```
