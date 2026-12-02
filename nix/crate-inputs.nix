{ lib, craneLibrary, workspace }:
let
  lock = fromTOML (builtins.readFile ../Cargo.lock);
  # Cargo qualifies dependency names with a version or source only when ambiguous.
  index = builtins.listToAttrs (lib.concatMap (p:
    let
      versioned = "${p.name} ${p.version}";
      source = builtins.head (lib.splitString "#" p.source);
      keys = [ p.name versioned ] ++ lib.optional (p ? source) "${versioned} (${source})";
    in
    map (key: lib.nameValuePair key p) keys
  ) lock.package);
in
{ package, cargoToml, extraFiles }:
let
  closure = builtins.genericClosure {
    startSet = [ { key = package; } ];
    operator = item: map (key: { inherit key; }) (index.${item.key}.dependencies or [ ]);
  };
  packages = map (item: index.${item.key}) closure;
  packageDir = p:
    if p.name == package then builtins.dirOf cargoToml
    else ../. + "/${workspace.workspace.dependencies.${p.name}.path}";
  dirs = map packageDir (builtins.filter (p: !(p ? source)) packages);
  manifest = workspace // {
    workspace = workspace.workspace // {
      members = map (dir: lib.removePrefix "${toString ../.}/" (toString dir)) dirs;
      dependencies = lib.filterAttrs (name: dep: packageNames ? ${dep.package or name})
        workspace.workspace.dependencies;
    };
  };
  packageNames = lib.genAttrs (map (p: p.name) packages) (_: true);
in
{
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions (extraFiles ++ lib.concatMap (dir: [
      (dir + "/Cargo.toml")
      (craneLibrary.fileset.rust dir)
    ]) dirs);
  };
  postPatch = ''
    cp ${craneLibrary.writeTOML "Cargo.toml" manifest} Cargo.toml
  '';
  cargoLockParsed = lock // { package = packages; };
  # Cargo drops unused features and target edges when resolving the smaller workspace.
  postConfigure = ''
    cargo metadata --offline --format-version 1 > /dev/null
  '';
}
