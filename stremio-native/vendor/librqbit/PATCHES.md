# librqbit 8.1.1: local patches

Copy of crates.io `librqbit` 8.1.1. Every change is marked `STREMIO-NATIVE PATCH`.

## Faster takeover of the piece a video reader waits on

`src/torrent_state/live/mod.rs` (`try_steal_stream_head_piece`) and
`src/torrent_state/streaming.rs` (`head_pieces`).

Upstream hands each piece to exactly one peer. A piece is taken away from a
slow peer only after it has been in flight ten times longer than the stealing
peer's average piece time. When the first piece of a video lands on a slow peer,
faster peers fill the rest of the 32 MiB lookahead window and the player still
gets no byte. On 2027-01-01 Fight Club downloaded 29.6 MB at up to 409 KB/s
while the player waited on offset 0, and the source was abandoned.

With the patch, before reserving new work a peer that has already delivered
pieces takes over the piece an active reader is blocked on, once it has been in
flight for twice that peer's average piece time and at least 4 s. The peer
must have the piece. Chunks the old peer sends later are dropped, as with
upstream stealing. The peer bitfield is read before the torrent lock, in the
same order as `reserve_next_needed_piece`.

## Sparse download files on Windows

`src/storage/filesystem/fs.rs` (`set_sparse`). librqbit sets each selected file
to its full length before downloading. On NTFS a later write near the end of a
non-sparse file (MP4 `moov`, MKV cues, a resume point) makes Windows write
zeros over everything before it, synchronously, and other I/O on the file waits.
On 2027-01-01 `ensure_file_length` plus those writes held torrents in
"initializing" for up to 255 s, and a reader waited 30 s on a piece already on
disk. New files are now marked sparse with `FSCTL_SET_SPARSE` (no new
dependency; failure only logs a warning), as qBittorrent and libtorrent do.

## Startup diagnostics

Info-level events: `stream_reader_waiting_for_piece`, `stream_reader_piece_ready`,
`stream_head_piece_requested`, `stream_head_piece_stolen`,
`torrent_file_lengths_ensured`, `torrent_initialized_starting`.

When upgrading librqbit, reapply or drop this patch and remove the
`[patch.crates-io]` entry in the workspace `Cargo.toml`.
