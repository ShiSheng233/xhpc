#!/bin/sh
# Run in a build directory. An existing release archive can be used offline.
set -eu
version=3.5.2
sha256=a10d591825251e070f74c98df3daad195def4ed81b4a2de16169026aea33f6c8
archive=rsync-$version.tar.gz
if [ ! -f "$archive" ]; then
    curl -fLsS "https://download.samba.org/pub/rsync/src/$archive" -o "$archive.tmp"
    mv "$archive.tmp" "$archive"
fi
case $(uname -s) in
    Darwin) export MACOSX_DEPLOYMENT_TARGET=13.0; digest=$(shasum -a 256 "$archive") ;;
    Linux) digest=$(sha256sum "$archive") ;;
esac
if [ "${digest%% *}" != "$sha256" ]; then
    echo "Invalid SHA-256 for $archive" >&2
    exit 1
fi
work=$(mktemp -d ./build.XXXXXX)
trap 'rm -rf "$work"' EXIT
tar -xzf "$archive" -C "$work" --strip-components=1
(
    cd "$work"
    ./configure --disable-debug --disable-md2man --with-included-popt --with-included-zlib \
        --disable-openssl --disable-xxhash --disable-zstd --disable-lz4 --disable-idn \
        --disable-acl-support --disable-xattr-support
    make -j4 rsync
)
mkdir -p source
cp "$archive" "$work/COPYING" "$0" source/
install -m 755 "$work/rsync" rsync
