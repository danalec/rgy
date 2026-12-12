# Nginx and TLS: the certificate, the handshake and the timeout

The `ssl_certificate` and `ssl_certificate_key` directives name the
certificate and its private key. The certificate is what the client
verifies; the key is what the server proves it holds.

The `handshake_timeout` is how long the server waits for the TLS
handshake to finish. The default is one minute, and a handshake that
takes longer than that is a handshake that has failed. It is not a
setting for slow clients: it is a setting for the ones that are not
clients at all.

The `ssl_protocols` directive lists the versions the server will speak.
Leaving `TLSv1` and `TLSv1.1` in the list is a choice, and after 2020
it is usually the wrong one; the renegotiation vulnerability in OpenSSL
made it a security question as well as a protocol one.

The session cache is what makes a resumed handshake fast. The
`ssl_session_cache shared:SSL:10m` line is a shared cache of ten
megabytes, and a server with more sessions than that will evict them, so
the resumed handshake becomes a full one and the clients notice the
latency.

The cipher list is a preference, not a guarantee: the client's list and
the server's list are intersected, and the order only matters when both
sides offer the same set.

A certificate that has expired is the most common reason a handshake
fails, and the log says so plainly: the error names the certificate and
the date. Reading the error before reaching for the configuration is
almost always faster.
