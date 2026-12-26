{ pkgs, nativeOrt }:
let
  inherit (pkgs) lib;
  external = ../../tools/simulator/external;
  # Filter the local inputs per team. Rust changes and documentation edits
  # must not invalidate either C++ build.
  adapters = team: lib.fileset.toSource {
    root = external;
    fileset = lib.fileset.unions [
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
    ];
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
  nubots = pkgs.callPackage ./nubots.nix { inherit player nativeOrt; };
}
