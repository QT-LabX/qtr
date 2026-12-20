# Homebrew formula template for QT LabX Relay (`qtr`).
# Place in a tap repo such as `QT-LabX/homebrew-tap` at `Formula/qtr.rb`
# and update `version` + `sha256` from `SHA256SUMS.txt` on each GitHub Release.
class Qtr < Formula
  desc "Bounded, multi-engine AI CLI coordinator (Codex, AGY, Claude, Gemini)"
  homepage "https://github.com/QT-LabX/qtr"
  version "0.13.0"
  license "MIT"

  on_macos do
    if Hardware::CPU.arm?
      url "https://github.com/QT-LabX/qtr/releases/download/v#{version}/qtr-v#{version}-aarch64-apple-darwin.tar.gz"
      sha256 "REPLACE_WITH_MACOS_ARM64_SHA256"
    end
  end

  on_linux do
    if Hardware::CPU.intel?
      url "https://github.com/QT-LabX/qtr/releases/download/v#{version}/qtr-v#{version}-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "REPLACE_WITH_LINUX_X86_64_SHA256"
    end
  end

  def install
    bin.install "qtr"
  end

  test do
    assert_match "qtr #{version}", shell_output("#{bin}/qtr --version")
  end
end
