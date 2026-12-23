{ pkgs }:
let
  # Share pins with the container builder. Sensor plugins are only needed on the head.
  lines = pkgs.lib.splitString "\n" (builtins.readFile ./sdk.lock);
  packages = map (line:
    let fields = pkgs.lib.splitString " " line;
    in pkgs.fetchurl { sha256 = builtins.head fields; url = builtins.elemAt fields 1; }
  ) (builtins.filter (pkgs.lib.hasInfix "/hobot-multimedia") lines);
in
pkgs.runCommand "x5-camera-vendor" {
  nativeBuildInputs = [ pkgs.dpkg ];
  passthru = { inherit packages; };
  # The binary packages give copyright notices but no explicit redistribution license.
  meta.license = pkgs.lib.licenses.unfree;
} ''
  for package in ${toString packages}; do
    dpkg-deb -x "$package" sdk
  done
  mkdir -p "$out/usr/hobot/lib" "$out/usr/include"

  # libalog and libcjson are transitive dependencies of libcam and libvpf.
  cp -a sdk/usr/hobot/lib/lib{cam,vpf,hbmem,gdcbin,multimedia,alog,cjson}.so* "$out/usr/hobot/lib/"

  # Include closure of camera_driver_sys/bindgen/wrapper.h.
  cd sdk/usr/include
  cp -a cam_def.h gdc_bin_cfg.h gdc_cfg.h vin_cfg.h vse_cfg.h \
    hb_camera_{data_config,data_info,data_vpf,error,interface}.h \
    hb_media_{basic_types,codec,error}.h hb_mem_mgr.h hbn_{api,error,isp_api}.h \
    isp_{cfg,common,types}.h isp_feature "$out/usr/include/"
''
