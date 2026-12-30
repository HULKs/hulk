{ pkgs }:
let
  # Match the X5 image using jammy-updates/main/binary-arm64/Packages.
  deb = path: sha256: pkgs.fetchurl {
    url = "https://snapshot.ubuntu.com/ubuntu/20250801T000000Z/pool/main/${path}_arm64.deb";
    inherit sha256;
  };
  packages = [
    (deb "g/glibc/libc6_2.35-0ubuntu3.10"
      "683d0c80789748877e551bb4279e75374f6e3736720ce24de38e83949615ff31")
    (deb "g/glibc/libc6-dev_2.35-0ubuntu3.10"
      "48944cae481ce11e9dd774dff018b2e4eae6b52c047f8529590920166d725cbc")
    (deb "l/linux/linux-libc-dev_5.15.0-151.161"
      "341f204024ae5eeb7970d3fa10e6f697d7053638c0eadb64882eea5af5c41eef")
    (deb "g/gcc-12/libgcc-s1_12.3.0-1ubuntu1~22.04"
      "07eb923f1d1b4353aca6b3a9a409dbd37fd245627e33379486a17d3a2ef4615b")
    (deb "g/gcc-12/libstdc++6_12.3.0-1ubuntu1~22.04"
      "f9dc6d9f219a43c90d3e21fd9951a08f925ddf9e81e3a480b7032625070b08a2")
  ];
  gccDev = deb "g/gcc-12/libgcc-12-dev_12.3.0-1ubuntu1~22.04"
    "829f2f35481320bc91652bfc1fb3a4d4b700325cae8340b1e8d6c9a4b9be2256";
in
pkgs.runCommand "jammy-arm64-sysroot" {
  nativeBuildInputs = [ pkgs.dpkg ];
  passthru.packages = packages ++ [ gccDev ];
} ''
  mkdir -p "$out"
  cd "$out"
  for package in ${toString packages}; do
    dpkg-deb -x "$package" .
  done
  rm -rf etc usr/{bin,sbin,share} usr/lib/aarch64-linux-gnu/{audit,gconv}

  # Clang's GNU driver needs GCC startup objects and compiler builtins.
  dpkg-deb --fsys-tarfile ${gccDev} | tar -xf - --wildcards \
    './usr/lib/gcc/aarch64-linux-gnu/12/crt*.o' \
    ./usr/lib/gcc/aarch64-linux-gnu/12/libgcc{,_eh}.a

  for link in usr/lib/aarch64-linux-gnu/*.so; do
    if [[ -L $link ]]; then
      ln -srf "$out$(readlink "$link")" "$link"
    fi
  done
  ln -s libgcc_s.so.1 lib/aarch64-linux-gnu/libgcc_s.so
  ln -s libstdc++.so.6 usr/lib/aarch64-linux-gnu/libstdc++.so
''
