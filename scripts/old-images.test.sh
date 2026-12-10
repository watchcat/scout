#!/usr/bin/env bash
# Tests for scripts/old-images.sh. Run: scripts/old-images.test.sh
set -uo pipefail
cd "$(dirname "$0")"
. ./old-images.sh

fails=0
says() {  # name, the store's listing, the images to keep, what it must print, and 0 or 1
    local out status
    out=$(old_images "$2" "$3"); status=$?
    if [ "$status" -ne "$5" ]; then
        echo "FAIL $1: status $status, wanted $5: $out"; fails=$((fails + 1))
    elif [ "$out" != "$4" ]; then
        echo "FAIL $1: printed '$out', wanted '$4'"; fails=$((fails + 1))
    else echo "ok   $1"; fi
}

# As `k3s crictl images` names them, and as `docker images` does.
k3s='docker.io/library/scout:aaa1111
docker.io/library/scout:bbb2222
docker.io/library/scout:ccc3333
docker.io/library/agentrecall:native-c1510e5
docker.io/library/scout-tools:ddd4444
docker.io/rancher/klipper-lb:v0.4.17
quay.io/example/scout:eee5555'
docker='scout:aaa1111
scout:bbb2222
braindump:r15'

says "Scout's images that are not kept, and nobody else's" "$k3s" "scout:bbb2222
scout:ccc3333" "docker.io/library/scout:aaa1111" 0
says "docker's names for them" "$docker" "scout:bbb2222" "scout:aaa1111" 0
says "nothing, when all of Scout's are kept" "$docker" "scout:aaa1111
scout:bbb2222" "" 0
says "nothing, in a store with none of Scout's" "docker.io/library/agentrecall:native-c1510e5" "scout:bbb2222" "" 0
says "a keep list with nothing in it removes nothing" "$docker" "" "no image to keep was named" 1
says "nor one that names no image of Scout's" "$docker" "braindump:r15" "no image to keep was named" 1

[ "$fails" -eq 0 ] && echo "all passed" || { echo "$fails failed"; exit 1; }
