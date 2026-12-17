# Homebrew cask for Cove. scripts/release.sh fills in @VERSION@ and @SHA256@
# and writes the result to dist/cove.rb; copy that to Casks/cove.rb in the
# tap repository (github.com/m-akcan/homebrew-cove). Users then run:
#   brew tap m-akcan/cove && brew trust m-akcan/cove
#   brew install m-akcan/cove/cove
cask "cove" do
  version "@VERSION@"
  sha256 "@SHA256@"

  url "https://github.com/m-akcan/cove/releases/download/v#{version}/Cove-#{version}.dmg"
  name "Cove"
  desc "Small, fast Docker engine with its own hypervisor"
  homepage "https://github.com/m-akcan/cove"

  depends_on arch: :arm64
  depends_on macos: :sequoia
  # Cove runs Docker's engine; these are the commands that talk to it
  depends_on formula: "docker"
  depends_on formula: "docker-compose"
  depends_on formula: "docker-buildx"

  app "Cove.app"
  binary "#{appdir}/Cove.app/Contents/Helpers/cove"

  # The app isn't signed with an Apple Developer ID, so macOS would refuse to
  # open it; installing it through this cask is the consent to run it.
  # Then add a `cove` docker context (it doesn't switch to it).
  postflight_steps do
    run "/usr/bin/xattr",
        args:           ["-dr", "com.apple.quarantine", "{{appdir}}/Cove.app"],
        writable_paths: ["Cove.app"],
        writable_base:  :appdir,
        must_succeed:   false
    run "Cove.app/Contents/Helpers/cove",
        base:           :appdir,
        args:           ["context"],
        writable_paths: [".docker"],
        writable_base:  :home,
        must_succeed:   false
  end

  # stop the engine before its files go (uninstall and upgrade); containers
  # stop with it and start again with the engine
  uninstall_preflight_steps do
    run "Cove.app/Contents/Helpers/cove",
        base:           :appdir,
        args:           ["stop"],
        network_access: true,
        must_succeed:   false
  end
  uninstall quit: "dev.cove.app"

  # images, containers and volumes live in ~/.cove/data.img
  zap trash: "~/.cove"

  caveats <<~EOS
    Open Cove from Applications, then use it with:
      docker context use cove
    (docker context use default switches back.)
  EOS
end
