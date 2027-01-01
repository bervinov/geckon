# Homebrew formula. It lives in a separate repository, bervinov/homebrew-geckon, in the folder Formula. To install:
#   brew install bervinov/geckon/geckon
# make dist fills in the version and the checksum, the finished file is target/geckon.rb.
class Geckon < Formula
  desc "Runs Docker containers on your Mac and puts idle projects to sleep"
  homepage "https://github.com/bervinov/geckon"
  url "https://github.com/bervinov/geckon/releases/download/v@VERSION@/geckon-@VERSION@-macos-arm64.tar.gz"
  sha256 "@SHA256@"
  license all_of: ["Apache-2.0", "GPL-2.0-only"]

  depends_on arch: :arm64
  depends_on "docker"
  depends_on "docker-buildx"
  depends_on "docker-compose"
  depends_on macos: :sequoia

  def install
    bin.install "bin/geckon"
    share.install "share/geckon"
    prefix.install "geckon.app"
  end

  def caveats
    <<~EOS
      Start geckon and point the docker command to it:
        geckon start
        geckon use

      The window and the menu bar icon: open #{opt_prefix}/geckon.app

      Before brew uninstall run geckon uninstall: it stops the virtual machine and switches docker back.
    EOS
  end

  test do
    ENV["GECKON_HOME"] = testpath/"home"
    assert_equal "geckon #{version}", shell_output("#{bin}/geckon version").strip
    # A virtual machine does not start in the Homebrew sandbox, so we only check that the program answers.
    assert_match "geckon is not running", shell_output("#{bin}/geckon status", 1)
    assert_path_exists share/"geckon/initrd"
    system "codesign", "--verify", "--strict", prefix/"geckon.app"
  end
end
