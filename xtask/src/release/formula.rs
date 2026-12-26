use anyhow::{Result, bail};

const LICENSE_LINE: &str = "  license \"MIT\"\n";
const CLASS_END: &str = "  end\nend\n";
const REQUIREMENTS: &str = "
  depends_on arch: :arm64
  depends_on macos: :sonoma
";
const CAVEATS: &str = "
  def caveats
    <<~EOS
      Before you uninstall Lumeter, run:
        lumeter uninstall
      It removes the login item and the OTEL lines, which brew leaves behind.
    EOS
  end
";
const TEST: &str = r##"
  test do
    assert_match version.to_s, shell_output("#{bin}/lumeter --version")
  end
"##;

pub fn finish(formula: &str) -> Result<String> {
    let Some((head, body)) = formula.split_once(LICENSE_LINE) else {
        bail!("the formula has no MIT license line");
    };
    let Some(body) = body.strip_suffix(CLASS_END) else {
        bail!("the formula does not end with a method and the class");
    };
    Ok(format!(
        "{head}{LICENSE_LINE}{REQUIREMENTS}{body}  end\n{CAVEATS}{TEST}end\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM_DIST: &str = r##"class Lumeter < Formula
  desc "Native, read-only monitor for the coding agents on one machine (Claude Code, Codex CLI, Antigravity) on macOS"
  homepage "https://github.com/pbtkhoa/lumeter"
  version "0.1.0"
  if OS.mac?
    if Hardware::CPU.arm?
      url "https://github.com/pbtkhoa/lumeter/releases/download/v0.1.0/lumeter-aarch64-apple-darwin.tar.xz"
      sha256 "325216d1bc436125794d4f9ad7be8ad64c8064cc5b442d7537321aa6c31938ee"
    end
  end
  license "MIT"

  BINARY_ALIASES = {
    "aarch64-apple-darwin": {}
  }

  def target_triple
    cpu = Hardware::CPU.arm? ? "aarch64" : "x86_64"
    os = OS.mac? ? "apple-darwin" : "unknown-linux-gnu"

    "#{cpu}-#{os}"
  end

  def install_binary_aliases!
    BINARY_ALIASES[target_triple.to_sym].each do |source, dests|
      dests.each do |dest|
        bin.install_symlink bin/source.to_s => dest
      end
    end
  end

  def install
    if OS.mac? && Hardware::CPU.arm?
      bin.install "lumeter"
    end

    install_binary_aliases!

    # Homebrew will automatically install these, so we don't need to do that
    doc_files = Dir["README.*", "readme.*", "LICENSE", "LICENSE.*", "CHANGELOG.*"]
    leftover_contents = Dir["*"] - doc_files

    # Install any leftover files in pkgshare; these are probably config or
    # sample files.
    pkgshare.install(*leftover_contents) unless leftover_contents.empty?
  end
end
"##;

    #[test]
    fn the_formula_asks_for_macos_14_on_apple_silicon_and_names_lumeter_uninstall() {
        let formula = finish(FROM_DIST).expect("formula");

        assert!(formula.contains(
            "  license \"MIT\"\n\n  depends_on arch: :arm64\n  depends_on macos: :sonoma\n"
        ));
        let caveats = formula
            .split_once("  def caveats\n")
            .expect("caveats")
            .1
            .split_once("  end\n")
            .expect("end of caveats")
            .0;
        assert!(caveats.contains("    lumeter uninstall\n"));
    }

    #[test]
    fn brew_test_runs_the_installed_binary() {
        let formula = finish(FROM_DIST).expect("formula");

        assert!(formula.ends_with(
            "\n  test do\n    assert_match version.to_s, shell_output(\"#{bin}/lumeter --version\")\n  end\nend\n"
        ));
    }

    #[test]
    fn everything_dist_wrote_stays() {
        let formula = finish(FROM_DIST).expect("formula");

        for line in FROM_DIST.lines() {
            assert!(formula.contains(line), "{line}");
        }
    }

    #[test]
    fn a_formula_in_another_shape_is_an_error() {
        let error = finish("class Lumeter < Formula\nend\n").expect_err("refused");

        assert_eq!(error.to_string(), "the formula has no MIT license line");
    }
}
