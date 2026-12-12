# Postgres and VACUUM: the space that dead rows take

An update in Postgres does not overwrite the row: it writes a new version
and leaves a pointer to it. The old version is a dead tuple, and it
takes space until something reclaims it.

That something is VACUUM. It marks the dead tuples reusable, and it
updates the visibility map so a later scan can skip pages that are
entirely dead. It does not return the space to the operating system: that
is what VACUUM FULL does, and VACUUM FULL takes an exclusive lock on the
table for the duration.

Autovacuum is the daemon that runs VACUUM for you, on a schedule it
decides from the table's statistics. It is off in some templates and
has to be turned on, and a table with a hot update column needs its
scale factors tuned or autovacuum will not keep up with the dead tuples
it is creating.

The `xmin` and `xmax` columns are what make a row visible to one
transaction and invisible to another, and they are why a long-running
transaction can hold back the reclamation of every row it touched: the
vacuum cannot reclaim a tuple that a transaction might still see.

The transaction id wraparound is the failure that waits. The ids are
32 bits, and once they wrap, the difference between two ids is no
longer a difference. Autovacuum has an anti-wraparound pass that runs
more often on an old database, and the alarm goes off when the
wraparound is close enough to matter.

The `pg_stat_user_tables` view is where the dead tuple count is: the
`n_dead_tup` column against `n_live_tup` is the ratio that says whether
the autovacuum is keeping up.
