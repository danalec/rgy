# OpenSSL renegotiation and the handshake that failed

TLS renegotiation is a second handshake inside an established
connection, and it was the mechanism behind a denial of service: the
client could ask for a renegotiation, the server would do the work, and
the client could walk away.

The fix was to refuse client-initiated renegotiation entirely, and the
option that does it is `SSL_OP_NO_CLIENT_RENEGOTIATE`. A server with it
set answers a client's renegotiation request with a handshake failure,
and the client learns that renegotiation is not available.

The `renegotiation` command in the openssl client shows whether the
connection may renegotiate at all, and it is the first thing to check
when a peer refuses.

The related option is `SSL_OP_ALLOW_UNSAFE_LEGACY_RENEGOTIATION`,
which brings the old behaviour back for a peer that needs it, and it
brings the exposure back with it. It is a compatibility escape hatch
with a timer on it, not a setting to leave in place.

A version mismatch is the other common cause: the client speaks TLS 1.3
and the server only TLS 1.2, or the cipher suites the two sides offer do
not intersect. `openssl s_client -connect` with the `-tls1_2` and
`-tls1_3` flags says which side is the problem.

The session ticket key is a third cause, and a quieter one: a server
whose ticket key changed invalidates every ticket it ever issued, and
the clients that had them see a handshake that fails for no reason they
can see. The key is usually in a file that is read at startup, and
restarting with a different file is the whole of the change.
