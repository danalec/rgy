FROM python:3.13-slim-trixie
ARG RGY=0.9.4
ARG RGY_SHA=e975134ad9169445216f0bbd559087c758137ce720bfa7d9d0d2c2072f4b9b0d
ARG RGX=0.10.0
ARG RGX_SHA=4007e1d589f6a0650fafdda241ee20a04874f481c8ca0a746528945c9c6ca974
ARG RG=16.0.0
ARG RG_SHA=54268ab4643c00a290a29b0086066d64b3f56236dd805ec64629a86f9bd29fd0
ARG FD=10.5.2
ARG FD_SHA=7e2d07fa2b8807642aaec67b7e2972a9fbe4db26fcb340a7372392db42b26694
RUN apt-get update && apt-get install -y --no-install-recommends git curl ca-certificates && rm -rf /var/lib/apt/lists/*
RUN set -eu; cd /tmp; \
    get() { curl -fsSL --retry 4 -o t.tgz "$1"; echo "$2  t.tgz" | sha256sum -c -; mkdir x; tar xzf t.tgz -C x; \
            find x -type f -name "$3" -exec install -m755 {} /usr/local/bin/"$4" \; ; rm -rf x t.tgz; }; \
    get "https://github.com/danalec/rgy/releases/download/rgy-v$RGY/rgy-v$RGY-avx2-linux.tar.gz" "$RGY_SHA" searchctl rgy; \
    get "https://github.com/danalec/rgx/releases/download/rgx-v$RGX/rgx-v$RGX-avx2-linux.tar.gz" "$RGX_SHA" rgx rgx; \
    get "https://github.com/BurntSushi/ripgrep/releases/download/$RG/ripgrep-$RG-x86_64-unknown-linux-musl.tar.gz" "$RG_SHA" rg rg; \
    get "https://github.com/sharkdp/fd/releases/download/v$FD/fd-v$FD-x86_64-unknown-linux-musl.tar.gz" "$FD_SHA" fd fd
COPY scripts/bench-agent-search.py /bench/bench.py
RUN python /bench/bench.py corpus --corpus /corpus
ENTRYPOINT ["python", "/bench/bench.py"]
