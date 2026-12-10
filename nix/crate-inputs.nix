{ pkgs, craneLibrary, rustToolchain }:
let
  inherit (pkgs) lib;
  root = ../.;
  cargoFiles = craneLibrary.findCargoFiles root;
  manifests = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions ([ ../Cargo.lock ] ++
      map (path: root + lib.removePrefix (toString root) path) (cargoFiles.cargoTomls ++ cargoFiles.cargoConfigs));
  };
  dummySrc = craneLibrary.mkDummySrc { src = manifests; };
  cargoVendorDir = craneLibrary.vendorCargoDeps { src = manifests; };

  # Keep Crane's target placeholders and restore the original workspace manifests.
  skeleton = craneLibrary.mkDummySrc {
    src = manifests;
    extraDummyScript = ''
      cp -r --remove-destination ${manifests}/. "$out"
    '';
  };
  metadataFile = pkgs.runCommand "cargo-workspace.json" {
    nativeBuildInputs = [ rustToolchain ];
  } ''
    export CARGO_HOME="$TMPDIR/cargo"
    cargo metadata --manifest-path ${skeleton}/Cargo.toml --locked --offline \
      --all-features --format-version 1 --config ${cargoVendorDir}/config.toml > "$out"
  '';
  # Store paths in Cargo's JSON identify packages; the build inputs are set separately.
  metadata = builtins.fromJSON (builtins.unsafeDiscardStringContext (builtins.readFile metadataFile));
  dependencies = builtins.listToAttrs (map (node: lib.nameValuePair node.id (
    builtins.filter (dep: lib.any (kind: kind.kind != "dev") dep.dep_kinds) node.deps
  )) metadata.resolve.nodes);

  crateSources = package:
    let
      directory = lib.path.append root (lib.removePrefix "${metadata.workspace_root}/" (dirOf package.manifest_path));
      extraSource = path:
        builtins.addErrorContext "while reading package.metadata.nix.extra-sources for ${package.name}" (
          let source = lib.path.append directory path;
          in if builtins.pathExists source then source else throw "Source path does not exist: ${path}"
        );
    in
    [ (craneLibrary.fileset.rust directory) ] ++ map extraSource (package.metadata.nix.extra-sources or [ ]);
in
cargoToml:
let
  relativePath = lib.removePrefix "${toString root}/" (toString cargoToml);
  package = lib.findFirst (p: p.manifest_path == "${metadata.workspace_root}/${relativePath}")
    (throw "Cargo workspace has no package at ${relativePath}") metadata.packages;
  closure = builtins.genericClosure {
    startSet = [ { key = package.id; } ];
    operator = item: map (dep: { key = dep.pkg; }) dependencies.${item.key};
  };
  packageIds = lib.genAttrs (map (item: item.key) closure) (_: true);
  localPackages = builtins.filter (p: p.source == null && packageIds ? ${p.id}) metadata.packages;
  sources = lib.fileset.toSource {
    inherit root;
    fileset = lib.fileset.unions (lib.concatMap crateSources localPackages);
  };
in
{
  inherit cargoVendorDir dummySrc;
  src = skeleton;
  postPatch = ''
    # Fail the build if Cargo compiles a member omitted from the source selection.
    find . -name '*.rs' -type f -exec sed -i '1i compile_error!("missing workspace crate source");' {} +
    cp -r ${sources}/. .
  '';
}
