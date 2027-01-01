# stremio-native patches to `librqbit-dht`

Vendored verbatim from crates.io `librqbit-dht 5.3.1` (Apache-2.0), then
patched. Wired up through `[patch.crates-io]` in the root `Cargo.toml`. Every
change is marked with a `STREMIO-NATIVE PATCH` comment.

## UDP connection resets on Windows

On Windows, an ICMP "port unreachable" reply to a datagram sent earlier is
reported as `WSAECONNRESET` (10054) by the next `recv_from` on the same
unconnected UDP socket. Upstream treats every receive error as fatal, so the
first unreachable DHT node ends the framer and with it the whole DHT, about two
seconds after start-up (`framer quit: DHT UDP framer closed`). A datagram
larger than the 16 KiB receive buffer fails the same way on Windows with
`WSAEMSGSIZE` (10040), because Windows discards it where Linux truncates it;
in testing that ended the DHT after about four minutes. The reader now skips
`ConnectionReset`/`ConnectionRefused` and the Windows errors 10040, 10052 and
10054, and keeps listening.

When upgrading librqbit, check whether upstream fixed this and drop the patch.
