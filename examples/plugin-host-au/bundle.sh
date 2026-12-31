#!/bin/zsh
# Build the Plugin Host Audio Unit, assemble its .component bundle
# in examples/plugin-host-au/dist and install it in ~/Library/Audio/Plug-Ins/Components
# (SKIP_INSTALL=1 skips that). Then check it with: auval -v aufx Phst Symb
# Plugin Host is hand-written Rust, not a manifest, so package_plugin does not build it.
# The version comes from this crate's Cargo.toml. The bundle is signed ad hoc unless SIGN_ID
# names a Developer ID certificate, which signs it for notarization.
set -e
cd "$(dirname "$0")/../.."
V=$(sed -n 's/^version = "\(.*\)"$/\1/p' examples/plugin-host-au/Cargo.toml)
P=(${(s:.:)V})
AUV=$(( (P[1] << 16) | (P[2] << 8) | P[3] ))
cargo build --release -p plugin-host-au -p ruse-mcp
B="examples/plugin-host-au/dist/Plugin Host.component"
rm -rf "$B"
mkdir -p "$B/Contents/MacOS"
cp target/release/libplugin_host_au.dylib "$B/Contents/MacOS/Plugin Host"
# The Xcode 27 linker can lay the library out in a way macOS 27 refuses to load.
target/release/ruse-mcp align "$B/Contents/MacOS/Plugin Host"
cat > "$B/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>English</string>
	<key>CFBundleExecutable</key>
	<string>Plugin Host</string>
	<key>CFBundleIdentifier</key>
	<string>symbia-labs.plugin-host.au</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>Plugin Host</string>
	<key>CFBundlePackageType</key>
	<string>BNDL</string>
	<key>CFBundleSignature</key>
	<string>????</string>
	<key>CFBundleShortVersionString</key>
	<string>$V</string>
	<key>CFBundleVersion</key>
	<string>$V</string>
	<key>AudioComponents</key>
	<array>
		<dict>
			<key>name</key>
			<string>Symbia Labs: Plugin Host</string>
			<key>description</key>
			<string>Runs another Audio Unit. Choose it in the window, or let an agent load it and set its parameters.</string>
			<key>manufacturer</key>
			<string>Symb</string>
			<key>subtype</key>
			<string>Phst</string>
			<key>type</key>
			<string>aufx</string>
			<key>version</key>
			<integer>$AUV</integer>
			<key>factoryFunction</key>
			<string>PluginHostFactory</string>
			<key>sandboxSafe</key>
			<true/>
			<key>tags</key>
			<array>
				<string>Effects</string>
			</array>
		</dict>
	</array>
</dict>
</plist>
PLIST
printf 'BNDL????' > "$B/Contents/PkgInfo"
if [[ -n $SIGN_ID ]]; then
  codesign --force --options runtime --timestamp --sign "$SIGN_ID" "$B"
else
  codesign --force --sign - "$B"
fi
echo "$B"
# Install through the shared script beside the repo when there is one; otherwise copy the bundle in.
if [[ -n $SKIP_INSTALL ]]; then
  echo "== install skipped (SKIP_INSTALL)"
elif [[ -x ../scripts/install-app.sh ]]; then
  ../scripts/install-app.sh "$B"
else
  D="$HOME/Library/Audio/Plug-Ins/Components/$(basename "$B")"
  mkdir -p "$(dirname "$D")"
  rm -rf "$D"
  ditto "$B" "$D"
  echo "== installed $(basename "$B") -> $D"
fi
