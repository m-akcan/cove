# Homebrew cask for Cove. scripts/release.sh fills in @VERSION@ and @SHA256@
# and writes the result to dist/cove.rb; copy that to Casks/cove.rb in the
# tap repository (github.com/m-akcan/homebrew-cove), then:
#   brew install --cask m-akcan/cove/cove
cask "cove" do
  version "@VERSION@"
  sha256 "@SHA256@"

  url "https://github.com/m-akcan/cove/releases/download/v#{version}/Cove-#{version}.dmg"
  name "Cove"
  desc "Small, fast Docker engine with its own hypervisor"
  homepage "https://github.com/m-akcan/cove"

  depends_on arch: :arm64
  depends_on macos: ">= :sequoia"

  app "Cove.app"
  binary "#{appdir}/Cove.app/Contents/Helpers/cove"

  # stop the engine before its files go (uninstall and upgrade); containers
  # stop with it and start again with the engine
  uninstall_preflight do
    system_command "#{appdir}/Cove.app/Contents/Helpers/cove",
                   args:         ["stop"],
                   must_succeed: false
  end
  uninstall quit: "dev.cove.app"

  # images, containers and volumes live in ~/.cove/data.img
  zap trash: "~/.cove"

  caveats <<~EOS
    Cove runs Docker's engine; it doesn't install the docker command.
    If you don't have it:  brew install docker
    Then:  export DOCKER_HOST=unix://$HOME/.cove/run/docker.sock
  EOS
end
