# Read [workspace.package].version, which Cargo also uses for pengudroid --version.
/^[[:space:]]*\[/ {
    workspace_package = $0 ~ /^[[:space:]]*\[workspace\.package\][[:space:]]*(#.*)?$/
}
workspace_package && /^[[:space:]]*version[[:space:]]*=[[:space:]]*"[0-9]+\.[0-9]+\.[0-9]+([+-][A-Za-z0-9.+-]+)?"[[:space:]]*(#.*)?$/ {
    split($0, parts, "\"")
    print parts[2]
    found = 1
    exit
}
END { if (!found) exit 1 }
