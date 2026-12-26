{ player, fetchFromGitHub, fetchzip, mold }:
let
  # The minimal desktop build needs just these two submodules.
  compiledNN = fetchFromGitHub {
    owner = "bhuman";
    repo = "CompiledNN";
    rev = "8332c8759f3911e08ded6ac7e088f85620b4c4b5";
    hash = "sha256-05JD54W8UivNTqir5Vm8+NfXriBbUAUu2l/QI/9JC6o=";
  };
  simRobot = fetchFromGitHub {
    owner = "bhuman";
    repo = "SimRobot";
    rev = "9deb6ae6b2a553211612affb757490736f96bfb3";
    hash = "sha256-E3Gf0V9J71FVeic12Kw2VNyZ7xsNdlaAmFsUFBNsvDQ=";
  };
  ort = fetchzip {
    url = "https://github.com/microsoft/onnxruntime/releases/download/v1.22.0/onnxruntime-linux-x64-1.22.0.tgz";
    hash = "sha256-MagTmIUfXRg9qR9R4r43j0s8Vx8LmfyoLRJDbJ6o7J8=";
  };
in
player "bhuman" {
  src = fetchFromGitHub {
    owner = "bhuman";
    repo = "BHumanCodeRelease";
    rev = "2e3374ba896da8288607f9a1881b876642fe18b8";
    hash = "sha256-vgwRAV+xyiyoVEdW8rBIIbAfoZ4wpJyF1fpkM6MhgKI=";
  };
  nativeBuildInputs = [ mold ];
  buildInputs = [ ];
  postPatch = ''
    cp -R ${compiledNN}/. Util/CompiledNN/
    cp -R ${simRobot}/. Util/SimRobot/
    mkdir -p Util/onnxruntime/lib/Linux
    cp -P ${ort}/lib/*.so* Util/onnxruntime/lib/Linux/
    printf %s 1.22.0 > Util/onnxruntime/lib/Linux/installed_version
    # Cached builds must not depend on the CPU features of the builder.
    substituteInPlace Make/CMake/CMakeLists.txt --replace-fail -march=native -march=x86-64-v3
  '';
  preConfigure = ''
    cmakeDir="$PWD/Make/CMake"
    cmakeFlagsArray+=("-DCMAKE_PROJECT_INCLUDE=$adapter/bhuman/Inject.cmake"
      "-DCMAKE_INSTALL_RPATH=$out/lib")
  '';
  cmakeFlags = [
    "-DMINIMAL_PROJECT=ON"
    "-DCMAKE_DISABLE_FIND_PACKAGE_Python3=TRUE"
    "-DCMAKE_BUILD_WITH_INSTALL_RPATH=ON"
  ];
  ninjaFlags = [ "k1-soccer" "k1-stand" "k1-motion" "k1-projection" ];
  installPhase = ''
    mkdir -p "$out"/{bin,lib,share/simulator,share/licenses}
    mkdir -p "$tests/bin"
    cp k1-soccer "$out/bin/"
    cp k1-{stand,motion,projection} "$tests/bin/"
    cp -P ${ort}/lib/*.so* "$out/lib/"
    cp -R ../Config "$adapter/bhuman/config" "$out/share/simulator/"
    cp ../License* "$out/share/licenses/"
    cp ${compiledNN}/LICENSE "$out/share/licenses/CompiledNN"
    cp ${simRobot}/LICENSE "$out/share/licenses/SimRobot"
    cp ${ort}/LICENSE "$out/share/licenses/onnxruntime"
    cp ${ort}/ThirdPartyNotices.txt "$out/share/licenses/"
  '';
}
