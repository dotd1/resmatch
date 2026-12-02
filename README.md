# resmatch

Keeps the desktop at an exclusive-fullscreen game's display mode until that game exits, instead of
flipping back to the desktop resolution every time you alt-tab. It is event driven, so the process
sleeps unless a display mode changes or the tracked game exits.

## Use

```
resmatch.exe              run (normally from autostart)
resmatch.exe --install    start with Windows (HKCU Run key)
resmatch.exe --uninstall  remove the autostart entry
resmatch.exe --restore    put every monitor back to its saved mode now
resmatch.exe --quit       stop the running instance
```

A prebuilt `resmatch.exe` and its SHA-256 are attached to each release.

## Build

```
cargo build --release            # target\release\resmatch.exe
cargo build --release --features trace   # debug log in %TEMP%\resmatch_trace.txt
```

`examples\fakegame.rs` and `examples\dxgame.rs` are test games for checking mode switches.
