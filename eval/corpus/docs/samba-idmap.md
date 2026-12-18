# Samba and the idmap: how POSIX ids become Active Directory SIDs

The idmap is the mapping between a POSIX uid and gid and an Active
Directory SID. Without it a Samba share either refuses every file or
mounts every file as the wrong owner.

The idmap configuration lives in the `smb.conf` file, under the `idmap
config` block. The `rid` backend maps a domain SID to a local uid from
the `uid range` option. The `tdb` backend stores the mapping in a local
database and needs a `passdb` to go with it.

When the idmap changes, the mapping the server already gave out is no
longer the mapping the server will give out, so every file that was
mounted under the old rule has to be remounted. The symptom is a share
that mounts and then reports the wrong owner on every file.

The `winbind` daemon does the mapping for a domain member. It caches the
mappings, and the cache is what makes a domain member fast; it is also
what makes a stale cache look like a broken idmap.

The test to run after a change is to mount the share as a user who is in
neither the old nor the new range, and to check that the file's owner is
the one the idmap says it should be.

The `idmap config` option and the `uid range` option have to agree with
the domain's own policy, or the mapping is right and the policy is
wrong, and the share will be refused by the server rather than by the
client.
