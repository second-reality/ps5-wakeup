# ps5-wakeup

Wake up a PS5 without Remote Play, using Spotify Connect.\
It doesn't need your Spotify or PlayStation credentials.

## Requirements

- A PS5 in rest mode (not turned off).
- Wake-up from Spotify enabled on the PS5:
  > Settings -> System -> Power Saving -> Features available in Rest mode ->
  > Enable Turning On PS5 from Spotify

## Download

Programs for Linux, macOS, Windows and Android are in the
[releases](https://github.com/second-reality/ps5-wakeup/releases).

## Usage

### Graphical application

```sh
ps5-wakeup-gui
```

It lists the PS5 consoles found on the network with their status, refreshed
every 5 seconds. Click on "Wake up" to wake up a console in rest mode.

<img src="assets/screenshot.png" width="420" alt="Window of ps5-wakeup-gui, listing a console turned on and another one in rest mode">

### Command line application

Wake up the PS5, if there is only one in rest mode:

```sh
ps5-wakeup
```

Choose the console when there are several, by name or by IP address:

```sh
ps5-wakeup --console PS5-017
ps5-wakeup --console 192.168.1.10
```

List the consoles in rest mode, with details about their Spotify Connect
service:

```sh
ps5-wakeup find-console
```

#### Options

| Option | Description | Default |
|---|---|---|
| `-c`, `--console <NAME\|IP>` | Console to wake up | the only one in rest mode |
| `-t`, `--timeout <SECONDS>` | How long to look for consoles | 2 |
| `-w`, `--wait <SECONDS>` | How long to wait for the console to wake up, once the request is sent | 60 |

`find-console` only accepts `--timeout`.

## Build

It needs Rust 1.88 or later, or 1.95 for the graphical application.

```sh
cargo build --release
```

To also build the graphical application, `ps5-wakeup-gui`:

```sh
cargo build --release --features gui
```

The programs are in `target/release`.

### Android application

See [android/README.md](android/README.md).

## Troubleshooting

**`no PS5 console found on the network`**: check that the console is in rest
mode and on the same network. A firewall on your computer may also block the
answers, which come from UDP port 9302 of the console. Try using its IP address
(`--console <IP>`), or a longer search (`--timeout 5`).

**`does not allow being woken up from Spotify (NOT-AUTHORIZED)`**: enable the
setting given in [Requirements](#requirements).

**`no Spotify Connect service found`**: the console was found, but did not
answer the query about Spotify Connect, sent to its UDP port 5353. A console
which just entered rest mode may not answer yet: try again a bit later.

**`cannot wake ...: GET http://...`**: the console was found, but its Spotify
Connect service did not answer the `getInfo` request. This may also happen when
it just entered rest mode: try again a bit later.

**`console did not wake up within 60s`**: the request was sent, but the console
did not report being on. Try a longer `--wait`.

## How it works

1. Broadcast a PlayStation device discovery request (UDP port 9302) on every
   network interface. Consoles answer with their name and state.
2. Ask the console for the port and path of its Spotify Connect service, with an
   mDNS query (UDP port 5353).
3. Check with a `getInfo` HTTP request, sent to the port and path found at step
   2, that it allows wake-up from Spotify.
4. Send an `addUser` HTTP request with empty credentials. This is what wakes up
   the console, even though it rejects the login. If it fails, it is sent again
   for up to 30 seconds, only if `getInfo` told that the console is sleeping.
5. Ask the console for its state until it is on.

See the
[Spotify Connect ZeroConf API](https://developer.spotify.com/documentation/commercial-hardware/implementation/guides/zeroconf)
for more details.

## License

[MIT](LICENSE)

This project is not affiliated with Sony or Spotify. It relies on undocumented
behavior of the console, which a system update may change.
