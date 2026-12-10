# Sourced by deploy-k3s.sh. Which of Scout's images a store on the node can
# let go of.
#
# Every deploy builds scout:<commit> in docker and imports it into k3s, and
# neither store forgets one: 155 images and 28 GB of them by 2026-12-10.
# The node is not Scout's alone, so only images named exactly `scout` are
# ever listed, and never one that is to be kept.
#
#   old_images "$(the store's images, one name:tag a line)" "$keep"
#
# `keep` is the images to leave, one `scout:<tag>` a line. Prints the
# names to remove, as the store wrote them, and returns 0; or prints why
# not and returns 1. With nothing of Scout's to keep it removes nothing:
# a keep list that did not arrive must not read as "keep none".
old_images() {
    local have=$1 keep=$2 name short
    if ! grep -qE '^scout:[^[:space:]]+$' <<<"$keep"; then
        echo "no image to keep was named"
        return 1
    fi
    while read -r name; do
        short=${name#docker.io/library/}
        [[ $short =~ ^scout:[^[:space:]]+$ ]] || continue
        grep -qxF "$short" <<<"$keep" && continue
        echo "$name"
    done <<<"$have"
    return 0
}
