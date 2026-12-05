# Install with:
#   brew tap pfesenmeier/nvleft https://github.com/pfesenmeier/nvleft
#   brew install --cask nvright
# After a release, set `version` and both sha256 values from the release's .sha256 files.
cask "nvright" do
  arch arm: "arm64", intel: "x86_64"

  version "0.4.0"
  sha256 arm:   :no_check,
         intel: :no_check

  url "https://github.com/pfesenmeier/nvleft/releases/download/v#{version}/nvright-macos-#{arch}.zip"
  name "nvright"
  desc "GPU-accelerated Neovim GUI"
  homepage "https://github.com/pfesenmeier/nvleft"

  depends_on macos: ">= :big_sur"
  depends_on formula: "neovim"

  app "nvright.app"
  # A script, not a symlink, so macOS finds the app bundle from the real path.
  shimscript = "#{staged_path}/nvright.wrapper.sh"
  binary shimscript, target: "nvright"

  preflight do
    File.write shimscript, <<~EOS
      #!/bin/sh
      exec '#{appdir}/nvright.app/Contents/MacOS/nvright' "$@"
    EOS
  end

  # Builds without a Developer ID are only ad-hoc signed: drop the download's
  # quarantine flag so Gatekeeper opens them. A notarized build doesn't need this.
  postflight do
    system_command "/usr/bin/xattr",
                   args: ["-dr", "com.apple.quarantine", "#{appdir}/nvright.app"]
  end

  zap trash: [
    "~/.config/nvright",
    "~/Library/Preferences/io.github.nvright.plist",
    "~/Library/Saved Application State/io.github.nvright.savedState",
  ]
end
