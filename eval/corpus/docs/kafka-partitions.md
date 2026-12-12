# Kafka partitions, replication and the consumer group

A partition is the unit of parallelism in Kafka. The number of partitions
is the number of consumers that can read the topic at once, and it is
fixed at the topic's creation unless the topic's configuration allows
it to grow.

The replication factor is how many copies of the partition live on
different brokers. A replication factor of one means a broker's disk
failure loses the partition; a replication factor of three means the
topic survives two broker failures.

The leader of a partition is the broker that serves the reads and
writes for it. The followers replicate. When the leader fails, one of
the followers is elected, and the clients see a short pause while it
happens. The `min.insync.replicas` setting is what says how many
replicas must have acknowledged a write for it to be counted as
committed.

The consumer group is what balances the partitions over the consumers:
each partition is read by exactly one consumer in the group, and a
consumer that joins the group takes over partitions from one that leaves
it. A consumer that polls slower than the others holds its partitions
until it is evicted.

The offset is where a consumer resumes. The offset is committed to the
group's offset storage, and a consumer that commits too often pays for
the commit, while one that commits too rarely replays messages after a
restart. `auto.offset.reset` decides what a consumer does when there is
no committed offset: earliest or latest.

Ordering is per partition, and only per partition. Two messages written
to the same partition arrive in order; two messages written to different
partitions have no order between them at all.
