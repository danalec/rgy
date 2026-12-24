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
  version "0.6.0"

  on_arm do
    url "https://github.com/danalec/rgy/releases/download/rgy-v0.6.0/rgy-v0.6.0-aarch64-apple-darwin.tar.gz"
    sha256 "3e87232471466b058b36a5e1eff5688798091dc42ebf0dc737ffb2716d030ce5"
  end

  on_intel do
    url "https://github.com/danalec/rgy/releases/download/rgy-v0.6.0/rgy-v0.6.0-x86_64-apple-darwin.tar.gz"
    sha256 "45d2f1b4e6cdda657490662a49bef5f3bd8d0b272da698ff97a1acc7d219b17b"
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
