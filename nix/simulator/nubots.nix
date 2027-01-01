{ player, nativeOrt, clangStdenv, fetchFromGitHub, fetchurl, cmake, ninja, eigen, yaml-cpp, python3 }:
let
  nubots = fetchFromGitHub {
    owner = "NUbots";
    repo = "NUbots_K1";
    rev = "023d1c41f736d62667eda3f77c852c3655ddba25";
    hash = "sha256-NGIdpOaw/AyJZpMjztKsiZWlDyWrsYFf98jchQEHcDg=";
  };

  # Use the versions the team built their role against. Keep these independent
  # of the adapter so they can be reused after a local change.
  dependency = src: cmakeFlags: clangStdenv.mkDerivation {
    pname = src.repo;
    version = builtins.substring 0 8 src.rev;
    inherit src cmakeFlags;
    nativeBuildInputs = [ cmake ninja ];
    env.CMAKE_POLICY_VERSION_MINIMUM = "3.5";
  };
  nuclear = dependency (fetchFromGitHub {
    owner = "Fastcode";
    repo = "NUClear";
    rev = "925dca0f31484a7df64fd335de5a6c9335483c7f";
    hash = "sha256-gJVPqD74hlZXU7oio3PLtYLKMpBDs1feK4zsxiLCHho=";
  }) [ "-DBUILD_TESTS=OFF" "-DCMAKE_CXX_FLAGS=-Wno-missing-template-arg-list-after-template-kw" ];
  fmt = dependency (fetchFromGitHub {
    owner = "fmtlib";
    repo = "fmt";
    rev = "c4ee726532178e556d923372f29163bd206d7732";
    hash = "sha256-nwlAzMkY1JdhLtes48VaNH9LS7GzqtPCwk2dZA/bGmQ=";
  }) [ "-DFMT_TEST=OFF" "-DFMT_DOC=OFF" ];
  nlopt = dependency (fetchFromGitHub {
    owner = "stevengj";
    repo = "nlopt";
    rev = "09b3c2a6da71cabcb98d2c8facc6b83d2321ed71";
    hash = "sha256-TgieCX7yUdTAEblzXY/gCN0r6F9TVDh4RdNDjQdXZ1o=";
  }) [
    "-DCMAKE_INSTALL_INCLUDEDIR=include" "-DNLOPT_TESTS=OFF"
    "-DNLOPT_PYTHON=OFF" "-DNLOPT_SWIG=OFF" "-DNLOPT_GUILE=OFF"
    "-DNLOPT_MATLAB=OFF" "-DNLOPT_OCTAVE=OFF"
  ];
  exprtk = fetchFromGitHub {
    owner = "ArashPartow";
    repo = "exprtk";
    rev = "1e4a80b5ec9b4832ed59c6faa65f625a01b18ef0";
    hash = "sha256-01QnQeUCpubOdDd0Bk0RBUoAsv+azB/kWd6vylBU/n0=";
  };
  casefy = fetchurl {
    url = "https://files.pythonhosted.org/packages/df/91/5af49c3e8269c2be2664d3d910226fef465b5cc6bfeb6a16912f8b06d7a8/casefy-1.1.1-py3-none-any.whl";
    hash = "sha256-aVuSR6SNn+m5O5JBJpk+4EDTOAZtr5PwoZJ3PpxyMGo=";
  };
in
player "nubots" {
  src = nubots;
  nativeBuildInputs = [ (python3.withPackages (ps: [ ps.protobuf ])) ];
  buildInputs = [ nuclear fmt nlopt yaml-cpp eigen nativeOrt ];
  env.PYTHONPATH = casefy;
  preConfigure = ''
    cmakeDir="$adapter/nubots/soccer"
    cmakeFlagsArray+=("-DNUBOTS=$PWD" "-DEXPRTK_INCLUDE_DIR=${exprtk}")
  '';
  doCheck = true;
  installPhase = ''
    mkdir -p "$out"/{bin,share/simulator,share/licenses}
    mkdir -p "$tests/bin"
    cp k1-nubots "$out/bin/"
    cp k1-walk k1-projection "$tests/bin/"
    cp -R config *.onnx "$out/share/simulator/"
    cp ../LICENCE "$out/share/licenses/NUbots"
    cp ${nuclear.src}/LICENSE "$out/share/licenses/NUClear"
    cp ${fmt.src}/LICENSE.rst "$out/share/licenses/fmt"
    cp ${nlopt.src}/COPYING "$out/share/licenses/NLopt"
    cp ${exprtk}/license.txt "$out/share/licenses/exprtk"
  '';
}
