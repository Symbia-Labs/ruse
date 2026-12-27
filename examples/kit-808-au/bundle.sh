#!/bin/zsh
# Build the RUSE 808 Audio Unit (a Music Device, aumu), assemble its .component bundle
# in examples/kit-808/dist and install it in ~/Library/Audio/Plug-Ins/Components
# (SKIP_INSTALL=1 skips that). Then check it with: auval -v aumu K808 Symb
# package_plugin in ruse-mcp packages effects only so far; this script stands in for it.
set -e
cd "$(dirname "$0")/../.."
cargo build --release -p plugin-kit-808-au -p ruse-mcp
B="examples/kit-808/dist/RUSE 808.component"
mkdir -p "$B/Contents/MacOS"
cp target/release/libkit_808_au.dylib "$B/Contents/MacOS/RUSE 808"
# The Xcode 27 linker can lay the library out in a way macOS 27 refuses to load.
target/release/ruse-mcp align "$B/Contents/MacOS/RUSE 808"
cat > "$B/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>English</string>
	<key>CFBundleExecutable</key>
	<string>RUSE 808</string>
	<key>CFBundleIdentifier</key>
	<string>symbia-labs.kit-808.au</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>RUSE 808</string>
	<key>CFBundlePackageType</key>
	<string>BNDL</string>
	<key>CFBundleSignature</key>
	<string>????</string>
	<key>CFBundleShortVersionString</key>
	<string>0.0.1</string>
	<key>CFBundleVersion</key>
	<string>0.0.1</string>
	<key>AudioComponents</key>
	<array>
		<dict>
			<key>name</key>
			<string>Symbia Labs: RUSE 808</string>
			<key>description</key>
			<string>An 808-style drum machine synthesized from oscillators, noise and filters.</string>
			<key>manufacturer</key>
			<string>Symb</string>
			<key>subtype</key>
			<string>K808</string>
			<key>type</key>
			<string>aumu</string>
			<key>version</key>
			<integer>1</integer>
			<key>factoryFunction</key>
			<string>Kit808Factory</string>
			<key>sandboxSafe</key>
			<true/>
			<key>tags</key>
			<array>
				<string>Synthesizer</string>
				<string>Drums</string>
			</array>
		</dict>
	</array>
</dict>
</plist>
PLIST
printf 'BNDL????' > "$B/Contents/PkgInfo"
codesign --force --sign - "$B"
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
