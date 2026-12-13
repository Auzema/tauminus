#!/bin/sh
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -eu
fail() { printf '%s\n' "$1" >&2; exit 1; }
private() { fail 'Private key contents are never shown.'; }
check_name() {
    lower=$(printf '%s' "${1##*/}" | LC_ALL=C tr A-Z a-z)
    case "$lower" in
        id_rsa|id_dsa|id_ecdsa|id_ecdsa_sk|id_ed25519|id_ed25519_sk|identity|*.key|*.ppk|*.p12|*.pfx) private ;;
    esac
}

# Base64 is decoded in awk, never by a base64 program: a BusyBox host may
# have no base64 applet, and its awk may have no math library (no ^). Each
# byte comes out as an octal escape that printf %b replays, NUL included.
# The typed command decodes this program with the same awk text
# (file-pager.ts reads it from here), so it holds no quote or backslash,
# which an interactive shell could change.
b64='BEGIN { a = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"; for (i = 0; i < 64; i++) v[substr(a, i + 1, 1)] = i; p[0] = 1; for (i = 1; i < 16; i++) p[i] = p[i - 1] * 2; s = sprintf("%c", 92) } { for (i = 1; i <= length($0); i++) { c = substr($0, i, 1); if (c in v) { b = b * 64 + v[c]; n += 6; if (n >= 8) { n -= 8; x = int(b / p[n]); b -= x * p[n]; printf "%s0%03o", s, x } } } }'
# Only whole, padded base64 is decoded: the program skips anything else, so
# anything else is refused here.
decode() {
    case "$1" in *[!A-Za-z0-9+/=]*|*=[!=]*|*===) return 1 ;; esac
    [ "$((${#1} % 4))" -eq 0 ] || return 1
    escapes=$(printf '%s' "$1" | LC_ALL=C awk "$b64") || return 1
    printf '%b' "$escapes"
}
# A sentinel preserves trailing newlines during command substitution.
root=$(decode "$1" && printf .) || fail 'Invalid project root'
root=${root%.}
path=$(decode "$2" && printf .) || fail 'Invalid project path'
path=${path%.}
case "$root" in /*) ;; *) fail 'Invalid project root' ;; esac
case "/$path/" in *//*|*/./*|*/../*) fail 'Invalid project path' ;; esac
check_name "$path"
# Resolve legitimate links, then pin the target parent as our working directory.
# The native open below operates on a single component, without following it.
cd -P "$root"
physical=$(pwd -P && printf .); physical=${physical%??}
platform=$(uname -s)
case "$platform" in
    Linux) target=$(realpath "./$path" && printf .); target=${target%??} ;;
    Darwin) target=$(/usr/bin/perl -MCwd=abs_path -e 'my $p=abs_path($ARGV[0]); defined($p) or die; print $p,"."' "./$path"); target=${target%.} ;;
    *) fail 'Cannot verify the open file on this host' ;;
esac
case "$target" in "${physical%/}/"*) ;; *) fail 'File is outside the project' ;; esac
check_name "$target"
parent=${target%/*}
cd -P "${parent:-/}"
check_parent() {
    # Refresh the physical cwd after capture, including after a directory rename.
    cd -P .
    here=$(pwd -P && printf .)
    [ "${here%??}" = "${parent:-/}" ] || fail 'Project directory changed'
}
check_parent
name=./${target##*/}

# Keep separate read and write descriptors on a private, unlinked snapshot.
# Only the snapshot is classified and paged. It cannot change with the source.
umask 077
tmp=/tmp
if [ "$platform" = Linux ] && [ -n "${3:-}" ]; then
    checked=$(physical_dir "$tmp") || fail 'Cannot verify the temporary directory'
    tmp=${checked%.}
fi
scratch=$(mktemp -d "$tmp/tauminus-pager.XXXXXXXX")
trap 'rm -f "$scratch/snapshot" "$scratch/extract-status"; rmdir "$scratch" 2>/dev/null || :' EXIT
trap 'exit 1' HUP INT TERM
exec 4>"$scratch/snapshot"
exec 3<"$scratch/snapshot" 5<"$scratch/snapshot"
rm "$scratch/snapshot"

# Keep the archive as the sole snapshot. Validate its one member before
# extracting directly into the classifier and pager.
snapshot_gnu() (
    unset TAR_OPTIONS
    export LC_ALL=C
    before=$(stat -c '%d:%i:%f:%s:%y:%z' "$1") || return 1
    tar --create --format=gnu --no-recursion --file=- -- "$1" >&4 2>/dev/null || return 1
    after=$(stat -c '%d:%i:%f:%s:%y:%z' "$1") || return 1
    [ "$before" = "$after" ] || return 1
    member=$(tar --list --verbose --quoting-style=escape --file=- <&5 2>/dev/null) || return 1
    case "$member" in -*) ;; *) return 1 ;; esac
)

archive=false
if [ "$platform" = Linux ] && [ -n "${3:-}" ]; then
    digest=$3
    case "$digest" in *[!0-9a-f]*|'') fail 'Invalid pager helper digest' ;; esac
    [ "${#digest}" -eq 64 ] || fail 'Invalid pager helper digest'
    reader=$(locate_reader "$digest") || fail 'Pager helper verification failed'
    "$reader" "$name" || fail 'Cannot snapshot a stable regular project file'
elif [ "$platform" = Linux ]; then
    archive=true
    snapshot_gnu "$name" || fail 'Cannot snapshot a stable regular project file'
else
    /usr/bin/perl -MFcntl=:DEFAULT,:mode -e '
        sysopen(my $f, $ARGV[0], O_RDONLY|O_NOFOLLOW|O_NONBLOCK|O_NOCTTY) or die "Cannot open file";
        my @before=stat($f); @before && S_ISREG($before[2]) or die "Not a regular file";
        my $path="\0"x1024; fcntl($f,50,$path) or die "Cannot verify the open file";
        $path =~ s/\0.*//s; $path eq $ARGV[1] or die "File is outside the project";
        my $total=0;
        while ($total < $before[7]) {
            my $n=sysread($f,my $buf,65536); defined($n) && $n or die "Source changed";
            $total+=$n; $total <= $before[7] or die "Source changed";
            print STDOUT $buf or die "Cannot write pager snapshot";
        }
        my @after=stat($f);
        @after && $after[7]==$total && $after[9]==$before[9] && $after[10]==$before[10] or die "Source changed";
        close(STDOUT) or die "Cannot finish pager snapshot";
    ' "$name" "$target" >&4
fi
exec 4>&-
check_parent

page_snapshot() {
# dd reads one bounded block from descriptor 3. Encode it as octal so the
# shell can replay the same bytes, including NULs, when the header is allowed.
prefix=$({ if dd bs=1 count=512 <&3 2>/dev/null; then printf S; else printf F; fi; } | od -A n -t u1 -v)
escaped=$(printf '%s\n' "$prefix" | LC_ALL=C awk '
    { for (i=1; i<=NF; i++) b[++n]=$i }
    END {
        # The last byte is the read status (ASCII S or F), outside the file data.
        if (!n || b[n--]!=83) exit 1
        for (i=1; i<=n; i++) out=out sprintf("\\0%03o", b[i])
        le=b[1]==255 && b[2]==254; be=b[1]==254 && b[2]==255
        i=(le || be) ? 3 : (b[1]==239 && b[2]==187 && b[3]==191 ? 4 : 1)
        while (i<=n) {
            c=b[i++]
            if (le || be) {
                if (i>n) break
                d=b[i++]; c=le ? c+256*d : 256*c+d
            } else if (c>=128) {
                # Decode whitespace the same way as the editor. Invalid UTF-8
                # is non-whitespace and cannot swallow an ASCII line boundary.
                width=c>=240 && c<=244 ? 3 : (c>=224 && c<=239 ? 2 : (c>=194 && c<=223 ? 1 : 0))
                # No ^: an awk without its math library (BusyBox) has none.
                c=width ? c%(width==1 ? 32 : (width==2 ? 16 : 8)) : 65533
                for (j=0; j<width; j++) {
                    if (i>n || b[i]<128 || b[i]>191) { c=65533; break }
                    c=c*64+b[i++]-128
                }
            }
            if (c==13 || c==10) c=10
            else if ((c>=9 && c<=12) || c==32 || c==133 || c==160 || c==5760 || (c>=8192 && c<=8202) || c==8232 || c==8233 || c==8239 || c==8287 || c==12288) c=32
            # A name before a parenthesis is a function call to BusyBox awk.
            ch=c>=1 && c<128 ? sprintf("%c",c) : "?"
            header=header ch
        }
        count=split(header, lines, "\n")
        for (i=1; i<=count; i++) {
            sub(/^ +/,"",lines[i])
            if (lines[i]=="" || lines[i] ~ /^#/) continue
            if (lines[i] ~ /^(-----BEGIN .*PRIVATE KEY|PuTTY-User-Key-File-|AGE-SECRET-KEY-)/) exit 1
            break
        }
        print out
    }') || private
{ printf '%b' "$escaped"; cat <&3; } | LESSSECURE=1 LESSOPEN= LESSCLOSE= LESS= less --
}
if [ "$archive" = true ]; then
    unset TAR_OPTIONS
    {
        status=0
        tar --extract --to-stdout --file=- <&3 || status=$?
        printf '%s\n' "$status" > "$scratch/extract-status"
    } | page_snapshot 3<&0
    # GNU tar receives SIGPIPE when the user quits less before EOF.
    read -r status < "$scratch/extract-status"
    case "$status" in 0|141) ;; *) fail 'Could not read the complete pager snapshot' ;; esac
else
    page_snapshot
fi
