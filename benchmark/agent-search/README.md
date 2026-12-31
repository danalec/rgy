# Agent searches: rgy and rgx beside ripgrep and fd

The searches a coding agent runs, timed as whole processes: find a file by
name without opening it, and find text in one repository or in several. The
numbers are in [results.md](results.md). This is a measurement, not a gate.

## Run it

```sh
docker build -f benchmark/agent-search/Dockerfile -t rgy-agent-bench .
docker run --rm --privileged --cpuset-cpus 0-3 -v "$PWD/out:/out" rgy-agent-bench \
    measure --session 1 --rounds 15 --cold 5 --out /out/disk-1.csv
python scripts/bench-agent-search.py render out/*.csv
```

`--privileged` is there for the cold rounds: it lets the container drop the
page cache, and the one it drops is the host's. Without it, only the file data
is dropped. Corpus in memory:

```sh
docker run --rm --cpuset-cpus 0-3 --tmpfs /ram:size=4g,exec -v "$PWD/out:/out" \
    --entrypoint sh rgy-agent-bench -c "cp -a /corpus /ram/corpus && TMPDIR=/ram \
    python /bench/bench.py measure --corpus /ram/corpus --medium tmpfs --out /out/tmpfs-1.csv"
```

The script is standard-library Python and runs without a container too:
`corpus --corpus <empty dir>`, then `measure` with `--rgy`, `--rgx`, `--rg` and
`--fd` naming the programs.

## What makes it fair

- **The answers are compared first.** Every tool must return the same set of
  results, line by line, or the scenario is not timed and the run exits 1.
- **The order is shuffled in every round**, so a slow minute on the host is
  shared by all the tools.
- **Several launches.** Each session is a new container with another order.
- **A verdict needs evidence.** The table says `undecided` when the 95%
  bootstrap interval of the ratio crosses 1, or with fewer than 5 runs.
- **Pinned inputs.** Seven public repositories at a tag, and archives checked
  by SHA-256. One repository also gets 20,000 ignored files in `node_modules`.
- **The same limits for all**: `.gitignore` respected, hidden files read,
  rgy's result, per-file and size caps lifted.

rgy is timed with its index saved and with no index: the second is what the
first search in a folder pays.

## What the numbers do not claim

- A container does not isolate the disk. `tmpfs` takes the disk out, and the
  cold rounds bring it in.
- On Windows a cold round drops file data only, so name searches, which read no
  file data, have no cold rows there. That host was measured without a
  container and with Defender on.
- The rgy and rgx builds are the AVX2 ones; ripgrep and fd ship one x86-64
  build each.
- Formats only rgy and rgx read (PDF, Office, archives) are not in the corpus,
  because no other tool here could give the same answer.
- `64mb-in-16k-files` and `64mb-in-1m-files` hold the same bytes and differ only
  in the size of the files. Small files are the common case here: 85% of the
  `.cs` files in the corpus are 16 KiB or less.
