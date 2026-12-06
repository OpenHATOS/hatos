#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
root=$PWD
# shellcheck source=scripts/imager-package-common.sh
source "$root/scripts/imager-package-common.sh"

require_dnf_repo=0
for arg in "$@"; do
    case "$arg" in
        --dnf-repo) require_dnf_repo=1 ;;
        *)
            echo "usage: $0 [--dnf-repo]" >&2
            exit 2
            ;;
    esac
done

if ! command -v rpmbuild >/dev/null 2>&1; then
    echo "rpmbuild is required (install on Fedora with: sudo dnf install rpm-build)" >&2
    exit 1
fi

version=$(imager_version "$root")
imager_validate_metadata "$root/packaging/imager"
imager_build_release_bins "$root"

out_root="$root/build/packages"
topdir="$out_root/rpm"
stage_parent="$topdir/stage"
stage_dir="$stage_parent/hatos-imager-$version"

rm -rf "$topdir"
mkdir -p "$topdir"/{BUILD,BUILDROOT,RPMS,SOURCES,SPECS,SRPMS,TMP} "$stage_parent"
imager_stage_tree "$root" "$stage_dir"

tar -C "$stage_parent" -czf "$topdir/SOURCES/hatos-imager-$version.tar.gz" "hatos-imager-$version"
cp "$root/packaging/imager/hatos-imager.spec" "$topdir/SPECS/hatos-imager.spec"

rpmbuild \
    --define "_topdir $topdir" \
    --define "_tmppath $topdir/TMP" \
    --define "_version $version" \
    -bb "$topdir/SPECS/hatos-imager.spec"

rpm_file=$(find "$topdir/RPMS" -name "hatos-imager-${version}-*.rpm" | head -n 1)
if [[ -z "$rpm_file" ]]; then
    echo "rpmbuild finished without producing an RPM under $topdir/RPMS" >&2
    exit 1
fi

cp "$rpm_file" "$out_root/"
final_rpm="$out_root/$(basename "$rpm_file")"
echo "Built RPM: $final_rpm"
echo "Install with: sudo dnf install $final_rpm"

if [[ "$require_dnf_repo" == "1" ]] || command -v createrepo_c >/dev/null 2>&1; then
    if ! command -v createrepo_c >/dev/null 2>&1; then
        echo "createrepo_c is required for --dnf-repo (install with: sudo dnf install createrepo_c)" >&2
        exit 1
    fi
    repo_dir="$out_root/dnf-repo"
    rm -rf "$repo_dir"
    mkdir -p "$repo_dir"
    cp "$final_rpm" "$repo_dir/"
    createrepo_c "$repo_dir"
    cat >"$repo_dir/hatos-imager-local.repo" <<REPO
[hatos-imager-local]
name=HATOS Imager Local Repository
baseurl=file://$repo_dir
enabled=1
gpgcheck=0
REPO
    echo "Built local DNF repo: $repo_dir"
    echo "Test with: sudo dnf --repofrompath=hatos-imager-local,file://$repo_dir --nogpgcheck install hatos-imager"
fi
