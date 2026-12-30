{ pkgs, robotPkgs, rustToolchain }:
let
  target = "aarch64-unknown-linux-gnu";
  toolchain = rustToolchain.override {
    targets = [ target ];
    extensions = [ "clippy" ];
  };
  jammy = import ./jammy.nix { inherit pkgs; };
  vendor = import ./vendor.nix { inherit pkgs; };
  lock = pkgs.writeText "sdk.lock" (pkgs.lib.concatMapStrings
    (deb: "${deb.outputHash} ${builtins.head deb.urls}\n")
    (jammy.packages ++ vendor.packages));
  sysroot = pkgs.runCommand "x5-sysroot" {
    meta.license = vendor.meta.license;
  } ''
    mkdir -p "$out"
    cp -r --no-preserve=mode ${jammy}/. ${vendor}/. "$out/"
    cp ${lock} "$out/sdk.lock"
  '';
  # The head uses Ubuntu's loader and libc. Nix's cc wrapper injects store paths.
  clang = pkgs.llvmPackages.clang-unwrapped;
  cc = pkgs.writeShellScript "x5-clang" ''
    exec ${clang}/bin/clang --target=aarch64-linux-gnu --sysroot=${sysroot} "$@"
  '';
  linker = pkgs.writeShellScript "x5-linker" ''
    exec ${cc} --ld-path=${pkgs.llvmPackages.lld}/bin/ld.lld \
      -Wl,--dynamic-linker=/lib/ld-linux-aarch64.so.1 "$@"
  '';
  runner = "${pkgs.qemu-user}/bin/qemu-aarch64 -L ${sysroot} -E LD_LIBRARY_PATH=/usr/hobot/lib -E LD_BIND_NOW=1";
  sdkEnv = {
    # Clippy interprets SYSROOT as the Rust toolchain root.
    X5_SYSROOT = "${sysroot}";
    CARGO_BUILD_TARGET = target;
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER = "${linker}";
    CC_aarch64_unknown_linux_gnu = "${cc}";
    AR_aarch64_unknown_linux_gnu = "${robotPkgs.stdenv.cc.bintools.bintools}/bin/${target}-ar";
    LIBCLANG_PATH = "${clang.lib}/lib";
    BINDGEN_EXTRA_CLANG_ARGS_aarch64_unknown_linux_gnu = "--sysroot=${sysroot}";
  };
in
{
  inherit sysroot toolchain sdkEnv runner;
  shell = pkgs.mkShell {
    nativeBuildInputs = [ toolchain pkgs.binutils ];
    env = sdkEnv // { CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER = runner; };
    shellHook = ''
      unset CARGO_ENCODED_RUSTFLAGS
      if ! head_build_root="$(realpath -e -- "''${HULK_HEAD_BUILD_ROOT:-$PWD}")"; then
        printf 'Head SDK: cannot resolve build root\n' >&2
        exit 1
      fi
      export CARGO_TARGET_DIR="$head_build_root/target/head"
      unset head_build_root HULK_HEAD_BUILD_ROOT
    '';
  };
}
