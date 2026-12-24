# Redis in a cluster: slots, failover and the hash tags

A Redis cluster splits the keyspace into 16384 hash slots, and each slot
is served by one node. A key's slot is the CRC16 of its name modulo
16384, and the mapping from slot to node lives in the cluster's gossip.

The hash tag is the part of the key between the first `{` and the first
`}` after it. Two keys with the same tag land in the same slot, which is
how a script that touches several keys is kept on one node. The tag is
the tag, not the whole key: `{user1000}.profile` and `{user1000}.settings`
are in the same slot, and `{user1000}.profile` and `{user2000}.profile`
are not.

Failover is the cluster's answer to a node dying. The replicas of the
failed node's slots are promoted, and the clients are told. The
promotion is a vote among the replicas, and it needs the majority of the
master's replicas to agree, which is why an odd number of replicas is
the usual advice.

The `cluster-require-full-coverage` setting decides what happens when
some slots are not covered: with it on, the whole cluster refuses
requests; with it off, the uncovered slots alone fail. Turning it off is
a trade of correctness for availability, and the choice belongs to the
person who owns the data.

The `CLUSTER INFO` line that matters is `cluster_state`: ok means every
slot is covered, fail means at least one is not.

A client that does not follow redirections sees `MOVED` and `ASK` errors
that it is expected to handle, and a client that follows them but caches
the slot map for too long will be redirected more than it should be. The
slot map changes when a node joins or leaves, and the client's view of it
has to change with it.
