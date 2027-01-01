{ player, fetchFromGitHub, mold }:
player "roboeireann" {
  src = fetchFromGitHub {
    owner = "roboeireann";
    repo = "RoboEireannCodeRelease";
    rev = "2e81de97423d1e4023bc71c3010712751eff651f";
    hash = "sha256-I6GZ8s4KaChild0cmXwkn4MHZTQIqIT4tq6EthjGtYw=";
  };
  nativeBuildInputs = [ mold ];
  buildInputs = [ ];
  postPatch = ''
    substituteInPlace Make/CMake/CMakeLists.txt \
      --replace-fail -march=native -march=x86-64-v3 \
      --replace-fail -fuse-ld=lld -fuse-ld=mold
    # The 3v3 scenario ships in Behaviour, but the provider opens REBehaviour.
    mv Config/Scenarios/RC2026-3v3/{Behaviour,REBehaviour}
    # Each player shares the simulator terminal. Retain native errors.
    substituteInPlace Src/Libs/TextLogging/TextLogging.h \
      --replace-fail 'return enabledLevel >= level;' 'return enabledLevel >= level && level <= Level::ERROR;'
    # The desktop enum serializer uses the upper/lower aliases for color/depth.
    for file in Config/Locations/Default/K1/cameraSettings.cfg \
                Config/Robots/Default/K1/{cameraIntrinsics,coordinateSystemProvider}.cfg \
                Config/Robots/SimulatedK1/SimulatedK1/cameraCalibration.cfg; do
      substituteInPlace "$file" --replace-fail 'color =' 'upper =' --replace-fail 'depth =' 'lower ='
    done
  '';
  preConfigure = ''
    cmakeDir="$PWD/Make/CMake"
    cmakeFlagsArray+=("-DCMAKE_PROJECT_INCLUDE=$adapter/roboeireann/Inject.cmake"
      "-DCMAKE_INSTALL_RPATH=$out/lib")
  '';
  cmakeFlags = [
    "-DMINIMAL_PROJECT=ON"
    "-DCMAKE_DISABLE_FIND_PACKAGE_Python3=TRUE"
    "-DCMAKE_DISABLE_FIND_PACKAGE_OpenSSL=TRUE"
    "-DCMAKE_BUILD_WITH_INSTALL_RPATH=ON"
  ];
  ninjaFlags = [ "k1-roboeireann" "k1-projection" ];
  installPhase = ''
    mkdir -p "$out"/{bin,lib,share/simulator,share/licenses}
    mkdir -p "$tests/bin"
    cp k1-projection "$tests/bin/"
    cp k1-roboeireann "$out/bin/"
    cp ../Util/onnxruntime/lib/Linux/libonnxruntime.so.* "$out/lib/"
    cp -R ../Config "$out/share/simulator/"
    rm -r "$out/share/simulator/Config/NeuralNets/TRTVision"
    cp ../Licen* "$out/share/licenses/"
    for lib in CompiledNN SimRobot fmt onnxruntime; do
      cp "../Util/$lib/LICENSE" "$out/share/licenses/$lib"
    done
    cp ../Util/onnxruntime/ThirdPartyNotices.txt "$out/share/licenses/"
  '';
}
