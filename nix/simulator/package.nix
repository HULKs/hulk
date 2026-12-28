{ pkgs, nativeOrt }:
let
  inherit (pkgs) lib;
  external = ../../tools/simulator/external;
  # Filter the local inputs per team. Rust changes and documentation edits
  # must not invalidate the C++ builds.
  adapters = team: lib.fileset.toSource {
    root = external;
    fileset = lib.fileset.unions ([
      (external + "/robot.proto")
      (external + "/projection.hpp")
      (external + "/patch.cmake")
      (external + "/booster/CMakeLists.txt")
      (external + "/booster/client.cpp")
      (external + "/booster/include")
      (lib.fileset.fileFilter (file:
        file.name == "CMakeLists.txt" || file.name == "nuclear" ||
        lib.any file.hasExt [ "cmake" "cpp" "hpp" "cfg" "py" ]
      ) (external + "/${team}"))
    ] ++ lib.optionals (team == "roboeireann") (map (file: external + "/bhuman/${file}") [
      "soccer.cpp" "perception.cpp" "projection.cpp" "configuration.hpp" "transport.cpp" "transport.hpp"
    ]));
  };

  player = team: attrs: pkgs.clangStdenv.mkDerivation (attrs // {
    pname = "simulator-${team}";
    version = builtins.substring 0 8 attrs.src.rev;
    # Normal launches only need the match client. The external test shell
    # also selects the acceptance fixtures from the same build.
    outputs = [ "out" "tests" ];
    meta.outputsToInstall = [ "out" ];
    strictDeps = true;
    adapter = adapters team;
    nativeBuildInputs = (with pkgs; [ cmake ninja protobuf ]) ++ attrs.nativeBuildInputs;
    buildInputs = (with pkgs; [ protobuf abseil-cpp zlib ]) ++ attrs.buildInputs;
    # A full set of concurrent C++ compiles can exhaust RAM on many-core hosts.
    preBuild = ''
      if (( NIX_BUILD_CORES > 8 )); then NIX_BUILD_CORES=8; fi
    '';
    postFixup = ''
      for exe in "$out"/bin/* "$tests"/bin/*; do
        if patchelf --print-rpath "$exe" | tr : '\n' | grep -v '^/nix/store/'; then
          echo "Unexpected runtime search path in $exe" >&2
          exit 1
        fi
      done
    '';
  });
in rec {
  bhuman = pkgs.callPackage ./bhuman.nix { inherit player; };
  roboeireann = pkgs.callPackage ./roboeireann.nix { inherit player; };
  nubots = pkgs.callPackage ./nubots.nix { inherit player nativeOrt; };

  testEnvironment = {
    BOOSTER_SDK_SOURCE = pkgs.fetchFromGitHub {
      owner = "BoosterRobotics";
      repo = "booster_robotics_sdk";
      rev = "b002d9ecd261edc9ed6f98e3da4320694b8a474c";
      hash = "sha256-kQZEHsKRF8k5xLM1RCiRzwcBKIl17sp377WwHrjO3V8=";
    };
    K1_STAND_CWD = "${bhuman}/share/simulator";
    K1_MOTION_CWD = "${bhuman}/share/simulator";
    K1_SOCCER_CWD = "${bhuman}/share/simulator";
    K1_WALK_CWD = "${nubots}/share/simulator";
    K1_ROBOEIREANN_CWD = "${roboeireann}/share/simulator";
    K1_NUBOTS_CWD = "${nubots}/share/simulator";
    K1_STAND_CLIENT = "${bhuman.tests}/bin/k1-stand";
    K1_MOTION_CLIENT = "${bhuman.tests}/bin/k1-motion";
    K1_SOCCER_CLIENT = "${bhuman}/bin/k1-soccer";
    K1_BHUMAN_PROJECTION = "${bhuman.tests}/bin/k1-projection";
    K1_ROBOEIREANN_CLIENT = "${roboeireann}/bin/k1-roboeireann";
    K1_ROBOEIREANN_PROJECTION = "${roboeireann.tests}/bin/k1-projection";
    K1_NUBOTS_PROJECTION = "${nubots.tests}/bin/k1-projection";
    K1_WALK_CLIENT = "${nubots.tests}/bin/k1-walk";
    K1_NUBOTS_CLIENT = "${nubots}/bin/k1-nubots";
  };
}
