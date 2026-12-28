# Handicap Chess

A desktop chess app for two players of different strengths. It is written in Rust with egui and played over a direct TCP connection. The host can give either player handicaps, and any combination of them:

- **Material odds**: remove pieces from the starting position, using presets or by clicking pieces.
- **Time odds**: each player has their own base time and increment.
- **Best-move hints**: N per game. The player chooses when to use one and sees the engine's top move.
- **Piece-type hints**: M per game, or unlimited. The player sees only which piece type the engine would move, not where it goes. When unlimited, the piece type is shown automatically at the start of every turn.

Hint use is visible to both players. After the game, both players get a full engine analysis: an eval graph, inaccuracy/mistake/blunder markers, accuracy, best lines, free exploration and PGN export.

The players can chat during the lobby, the game and the analysis. System notices (hints used, draw offers, results, and so on) appear in the chat and as pop-ups. Moves, captures, castling, game start, game end and engine hints have sound effects. The sounds are WAV files in `assets/sounds/`, embedded at build time; replace a file and rebuild to change a sound. Volume is set in **Settings**.

## Running

```sh
cargo run --release
```

1. One player clicks **Host** and opens a port (default 7878). The hosting screen lists the host's LAN addresses. Playing over the internet requires port forwarding.
2. The other player enters `ip:port` and clicks **Join**.
3. The host sets up the game in the lobby. The guest clicks **Ready**, then the host starts the game.

### Engine

Hints and analysis use a **UCI engine** that runs locally on each player's machine. By default the app uses `stockfish` from your `PATH`. Install it with your package manager (for example `pacman -S stockfish` or `brew install stockfish`), or download it from stockfishchess.org.

In **Settings** you can point the app at any UCI engine (Leela/lc0, for example), pass command-line arguments, and set any option the engine advertises. Engine strength can be limited with Stockfish's `Skill Level` or with the standard `UCI_LimitStrength`/`UCI_Elo` options. The host chooses hint strength in the lobby, so both players agree on it. Analysis strength is a local setting.

## Networking

The host is authoritative over moves, clocks, hints and the result. The guest predicts its own actions: a move appears instantly and is confirmed or rolled back by the host. Premoves are supported. Clocks use lag compensation, so network latency up to the round-trip time (capped at 1 s per move) isn't charged to the player.

## Development

On Linux, building needs the ALSA development headers for audio (`libasound2-dev` on Debian/Ubuntu, `alsa-lib` on Arch).

```sh
cargo test     # Stockfish tests run when `stockfish` is on PATH (or set HC_ENGINE=/path/to/engine)
```

Cross-compilation uses [`cross`](https://github.com/cross-rs/cross), which needs Docker or Podman:

```sh
cargo install cross
cross build --release --target x86_64-pc-windows-gnu
```

`cross` has no ready-made macOS image because of Apple's SDK licensing. To build for macOS, build a macOS image yourself with [cross-toolchains](https://github.com/cross-rs/cross-toolchains), or build on a Mac. CI also builds and tests on all three platforms.

## Credits

Piece images are the "cburnett" set by Colin M.L. Burnett, which is available under the GPLv2+, BSD and GFDL licenses (via Wikimedia Commons / lichess).
