# SPDX-License-Identifier: AGPL-3.0-only
#
# The Homebrew formula for rgy.
#
# The package is called rgy-search because `rgy` is taken on crates.io (a
# GameBoy emulator library); on homebrew the name is free, and one name
# across the registries is worth more than the shorter one. The binaries
# inside keep the names they have everywhere else (searchctl, searchd), the
# project itself is still rgy, and the repository is danalec/rgy.
#
# The 0.1.12 release carries both macOS archives, built and smoked on the
# CI runners. The URLs below name those files; the digests are their
# placeholders until the publish step rewrites them.
# scripts/publish-release.sh rewrites them from the combined SHA256SUMS in
# .dist/, so a formula that names one release and pins another's digest
# cannot be published. scripts/publish-homebrew.sh (.ps1 on Windows) copies
# this file to the danalec/homebrew-rgy tap on release day; the tap is a
# distribution point, not a second source of truth.
class RgySearch < Formula
  desc "Whole-filesystem name search and content search in one stack"
  homepage "https://github.com/danalec/rgy"
  license "AGPL-3.0-only"
  version "0.9.0"

  on_arm do
    url "https://github.com/danalec/rgy/releases/download/rgy-v0.9.0/rgy-v0.9.0-aarch64-apple-darwin.tar.gz"
    sha256 "455db59fe2435a82b538ed0a18d72527ec42e2aa0f2613c6a2529c71d8a8a8f2"
  end

  on_intel do
    url "https://github.com/danalec/rgy/releases/download/rgy-v0.9.0/rgy-v0.9.0-x86_64-apple-darwin.tar.gz"
    sha256 "d03bccc38d01ef8b6061f9a7aeac968fb45fc852e1718e90a29471194ae11ed5"
  end

  def install
    bin.install "searchctl", "searchd", "rgy-autostart", "rgxy"
    # The command the project is named after: another name for the one
    # searchctl, and a link rather than a copy.
    bin.install_symlink "searchctl" => "rgy"
  end

  test do
    (testpath / "invoice.txt").write("hello")
    out = shell_output("#{bin}/searchctl --root #{testpath} --index #{testpath}/rgy.idx --count invoice")
    assert_equal "1", out.strip
  end
end
