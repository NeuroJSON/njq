# Built by packaging/linux/build.sh from a tree already made (no compilation here).
%global debug_package %{nil}
# the binary is stripped by build.sh already; no other changes to the files
%global __os_install_post %{nil}
%define _build_id_links none

Name:           njq
Version:        %{pkg_version}
Release:        1
Summary:        The jq language for JSON, binary JSON (BJData, MessagePack) and YAML
License:        BSD-3-Clause OR GPL-3.0-or-later
URL:            https://github.com/NeuroJSON/njq
AutoReqProv:    yes

%description
njq implements the jq 1.7 language, queries JSON, BJData, UBJSON, MessagePack and YAML
alike, converts between them, keeps typed N-D arrays typed, reads single members of
JSON-Mmap files, and runs JSONPath (RFC 9535) queries.

%install
cp -a %{pkg_root}/. %{buildroot}/

%files
/usr/bin/njq
/usr/share/man/man1/njq.1.gz
/usr/share/doc/njq
