#!/bin/bash
# Builds VanEck.app next to this script. Needs Rust and Apple's command line
# tools; Xcode is not required.
#
#   ./build.sh         build the app
#   ./build.sh model   only fetch and compile the gaze model (enough for cargo test)
set -euo pipefail
cd "$(dirname "$0")"

MODEL_URL=https://github.com/PINTO0309/screen-eye-tracking/releases/download/onnx/coreml_gaze.tar.gz
MODEL_SHA256=82201c46ccfa831e092f493accd058d199b73a22dbb705c6bb34d35151466e2d
IDENTIFIER=local.vaneck.VanEck
APP=VanEck.app
MODEL=build/Gaze.mlmodelc

build_model() {
    if [[ "$(cat build/model.sha256 2>/dev/null)" == "$MODEL_SHA256" && -d $MODEL ]]; then
        return
    fi
    mkdir -p build
    local archive=build/coreml_gaze.tar.gz
    if ! shasum -a 256 -c - <<<"$MODEL_SHA256  $archive" >/dev/null 2>&1; then
        echo "Downloading the gaze model (86 MB)"
        curl --fail --location --silent --show-error --retry 3 -o "$archive.part" "$MODEL_URL"
        shasum -a 256 -c - <<<"$MODEL_SHA256  $archive.part" >/dev/null ||
            { echo "The gaze model does not match its checksum" >&2; exit 1; }
        mv "$archive.part" "$archive"
    fi
    echo "Compiling the gaze model"
    local package
    package=$(mktemp -d build/package.XXXXXX)
    tar -xzf "$archive" -C "$package"
    cargo run --quiet --release --locked --bin compile-model -- "$package/model.mlpackage" "$MODEL"
    rm -r "$package"
    echo "$MODEL_SHA256" >build/model.sha256
}

build_app() {
    echo "Compiling VanEck"
    cargo build --quiet --release --locked --bin VanEck

    local staged=build/$APP
    rm -rf "$staged"
    mkdir -p "$staged/Contents/MacOS" "$staged/Contents/Resources"
    cp target/release/VanEck "$staged/Contents/MacOS/VanEck"
    cp -R "$MODEL" "$staged/Contents/Resources/Gaze.mlmodelc"
    local version
    version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
    sed -e "s/@IDENTIFIER@/$IDENTIFIER/" -e "s/@VERSION@/$version/" Info.plist >"$staged/Contents/Info.plist"
    plutil -lint -s "$staged/Contents/Info.plist"

    # macOS ties Camera and Screen Recording access to the signature. By default
    # an ad-hoc signature changes with every build, which silently voids that
    # access; naming the identifier as the requirement keeps it.
    codesign --force --sign - --identifier "$IDENTIFIER" \
        --requirements "=designated => identifier \"$IDENTIFIER\"" "$staged"
    codesign --verify --strict "$staged"

    rm -rf "$APP"
    mv "$staged" "$APP"
    echo "Built $PWD/$APP"
}

case "${1:-app}" in
    model) build_model ;;
    app) build_model; build_app ;;
    *) echo "usage: ./build.sh [model]" >&2; exit 2 ;;
esac
