# navidrome-annotation-sync

A [Navidrome](https://www.navidrome.org) plugin that keeps ratings and favourites (♥) equal on two Navidrome servers, for example one at home and one in the cloud. It syncs both ways, and the newest change wins.

It is written for and tested with Navidrome 0.66.0. Install it on one server only.

## What it does

- Syncs ratings and favourites of songs, albums and artists. Ratings and favourites are compared separately.
- The value that was changed last wins. Removing a rating or a favourite is a change too. A value without a time loses to any value with a time.
- Finds the same song on both servers by its `file_uid` tag (if you import one), then by album ID, disc, track and title, then by MusicBrainz recording ID. Albums and artists are matched by ID, which is the same on both servers if the files have the same tags and the servers the same `PID` settings.
- Songs with the same MusicBrainz recording ID, such as a single and its album version, share the newest rating and favourite. You can turn this off.
- Skips missing files and everything that is on one server only.
- Writes nothing if a server's response is not what the plugin expects, or if the servers' clocks are more than 2 minutes apart. An item whose change lies in the future is skipped, with a warning in the log.

## Installation

1. Download `annotation-sync.ndp` from the [releases](https://github.com/MarcinSkic/navidrome-annotation-sync/releases) into the plugins folder of one server (`plugins` in the data folder by default).
2. In Navidrome, open **Settings → Plugins**, rescan if the plugin is not listed, and open it.
3. Enter the settings below, limit the allowed hosts to your two servers, and enable the plugin.
4. The first run starts 15 seconds later, and also each time you save the settings. It is a dry run: look for `planned, not written` in Navidrome's log.
5. If the planned changes look right, back up both databases and turn the dry run off.

To update, replace the file, rescan, and enable the plugin again: Navidrome turns a plugin off when its file changes. The settings are kept.

## Settings

| Setting | Default | Meaning |
| --- | --- | --- |
| Local server address | `http://127.0.0.1:4533` | The server the plugin runs on |
| Cloud server address | | The other server. Use its final address: redirects are not followed |
| Account pairs | | A local account and its cloud counterpart, each with its username and password. Other accounts are never touched. Each pair is synced on its own, so an error in one does not stop the rest |
| Schedule | `0 * * * *` | Cron expression, every hour by default |
| Dry run | on | Only log the planned changes |
| Share between releases | on | See above |

## Good to know

- **The passwords are stored in the database of the server the plugin runs on**, and Navidrome's administrators can read them. The plugin needs them because Navidrome's own plugin API does not tell when a rating was set.
- Use `https://` for a server outside your network.
- There is no limit on the number of changes. If ratings are removed in bulk on one server, they are removed on the other one too. The log keeps the old values (`rating 5 -> no rating`).
- Navidrome stamps each write with the current time. Right before writing, the plugin reads the affected items again and leaves them for the next run if anything changed. Only a change made in the moment between that check and the write can be lost.

## Building

```sh
rustup target add wasm32-wasip1
cargo test
cargo build --release --target wasm32-wasip1
zip -j annotation-sync.ndp manifest.json target/wasm32-wasip1/release/plugin.wasm
```

The `nd-pdk` dependency is pinned to the commit of Navidrome 0.66.0.

## License

[GPL-3.0](LICENSE), like Navidrome, whose plugin development kit is part of the build.
