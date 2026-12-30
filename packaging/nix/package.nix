{
  lib,
  rustPlatform,
  fetchFromGitHub,
}:

rustPlatform.buildRustPackage rec {
  pname = "atf15xx-fitter";
  version = "1.0.1";

  src = fetchFromGitHub {
    owner = "close2";
    repo = "atf15xx-fitter";
    tag = "v${version}";
    # Replace with the real SRI hash via `nix-prefetch-url` or first build output.
    hash = lib.fakeHash;
  };

  cargoHash = lib.fakeHash;

  postInstall = ''
    install -Dm644 yosys/synth_atf15xx.ys "$out/share/atf15xx-fitter/synth_atf15xx.ys"
    install -Dm644 yosys/synth_atf15xx.ys "$out/share/atf15xx-fitter/yosys/synth_atf15xx.ys"
    install -Dm644 README.md "$out/share/doc/atf15xx-fitter/README.md"
    install -Dm644 LICENSE "$out/share/licenses/atf15xx-fitter/LICENSE"
    install -Dm644 data/LICENSE.prjbureau "$out/share/licenses/atf15xx-fitter/LICENSE.prjbureau"
  '';

  meta = {
    description = "Open-source place-and-route fitter for Microchip/Atmel ATF15xx CPLDs";
    homepage = "https://github.com/close2/atf15xx-fitter";
    changelog = "https://github.com/close2/atf15xx-fitter/releases/tag/v${version}";
    license = with lib.licenses; [ asl20 bsdZero ];
    maintainers = [ ];
    mainProgram = "atf15xx-fitter";
  };
}
