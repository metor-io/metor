#!/usr/bin/env bash
# Has ty check every program that the tests accept, since it must accept them too,
# and what it has to refuse.
set -euo pipefail
cd "$(dirname "$0")"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir "$dir/src"
METOR_ACCEPTED="$dir/src" METOR_PROGRAMS=40 cargo test -q --features verify --tests >/dev/null
# The compiler knows these names without an import, and ty does not.
sed -i '1i from dataclasses import dataclass; from enum import Enum, auto; from typing import Literal, Protocol, Self, overload' "$dir"/src/*.py
cp rejected.py "$dir/src"
sed "s|^typeshed = .*|typeshed = \"$PWD\"|" ty.toml > "$dir/ty.toml"
echo "$(ls "$dir/src" | wc -l) programs"
uvx ty@1.5.0 check --config-file "$dir/ty.toml" --project "$dir" --output-format concise "$dir/src" "$@"
