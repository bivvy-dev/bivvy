# shellcheck shell=sh

local_values() {
  printf 'your home folder\t%s\n' "$HOME"
  printf 'your username\t%s\n' "$(id -un)"
  printf 'this machine'"'"'s name\t%s\n' "$(hostname -s)"
  printf 'this machine'"'"'s name\t%s\n' "$(scutil --get ComputerName 2>/dev/null || true)"
  tailscale_cli="$(command -v tailscale 2>/dev/null || true)"
  if [ -z "$tailscale_cli" ] && [ -x /Applications/Tailscale.app/Contents/MacOS/Tailscale ]; then
    tailscale_cli=/Applications/Tailscale.app/Contents/MacOS/Tailscale
  fi
  tailnet_cache="$(records_dir)/tailnet-values.tsv"
  if [ -n "$tailscale_cli" ]; then
    tailnet_values="$("$tailscale_cli" status --json 2>/dev/null | perl -MJSON::PP -e '
      local $/;
      my $status = eval { JSON::PP->new->decode(<STDIN>) } or exit 0;
      my $suffix = $status->{MagicDNSSuffix} // "";
      print "your tailnet name\t$suffix\n" if length $suffix;
      for my $ip (@{ $status->{TailscaleIPs} // [] }) { print "this machine\x27s tailnet address\t$ip\n" }
      my $tailnet = ($status->{CurrentTailnet} // {})->{Name} // "";
      print "your tailnet name\t$tailnet\n" if length $tailnet;
      for my $node ($status->{Self} // {}, values %{ $status->{Peer} // {} }) {
        my $dns = $node->{DNSName} // "";
        $dns =~ s/\.$//;
        next unless length $dns;
        print "a tailnet machine\x27s name\t$dns\n";
        my ($label) = split /\./, $dns;
        print "a tailnet machine\x27s name\t$label\n" if $label =~ /[\d-]/ || length($label) >= 8;
        for my $ip (@{ $node->{TailscaleIPs} // [] }) { print "a tailnet machine\x27s address\t$ip\n" }
      }
    ' || true)"
    if printf '%s\n' "$tailnet_values" | grep -q '^your tailnet name'; then
      {
        printf '%s\n' "$tailnet_values"
        cat "$tailnet_cache" 2>/dev/null || true
      } | sort -u > "$tailnet_cache.new"
      mv "$tailnet_cache.new" "$tailnet_cache"
    elif [ ! -s "$tailnet_cache" ]; then
      printf 'missing\ttailnet details\n'
    fi
  fi
  if [ -s "$tailnet_cache" ]; then
    cat "$tailnet_cache"
  fi
  identity_cache="$(records_dir)/identity-values.tsv"
  email="$(git config --global user.email 2>/dev/null || true)"
  if [ -n "$email" ]; then
    printf 'your email name\t%s\n' "${email%@*}" >> "$identity_cache"
  fi
  if [ -s "$identity_cache" ]; then
    sort -u "$identity_cache" > "$identity_cache.new"
    mv "$identity_cache.new" "$identity_cache"
    cat "$identity_cache"
  fi
  ifconfig 2>/dev/null | perl -ne 'print "this machine\x27s network address\t$1\n" if /^\s*inet6? ((?!127\.0\.0\.1|::1\b|fe80:)[0-9a-fA-F.:]+)/'
}

sensitive_lines() {
  values_file="$(mktemp)"
  local_values > "$values_file.all"
  if grep -q '^missing	' "$values_file.all"; then
    rm -f "$values_file" "$values_file.all"
    return 3
  fi
  awk -F '\t' 'length($2) > 2' "$values_file.all" > "$values_file"
  rm -f "$values_file.all"
  perl -e '
    my @values;
    open my $values, "<", $ARGV[0] or die;
    while (my $entry = <$values>) {
      chomp $entry;
      my ($why, $value) = split /\t/, $entry, 2;
      push @values, [$why, $value];
    }
    my @found;
    while (my $entry = <STDIN>) {
      chomp $entry;
      my ($where, $text) = split /\t/, $entry, 2;
      next unless defined $text;
      my %why;
      for my $pair (@values) {
        my ($why, $value) = @$pair;
        $why{$why} = 1 if $text =~ /(?<![\w])\Q$value\E(?![\w])/i;
      }
      while ($text =~ /\b([A-Za-z0-9._%+-]+)@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})\b/g) {
        my ($local, $domain) = ($1, lc $2);
        my $address = lc "$local\@$domain";
        next if $address =~ /^(?:git\@(?:github\.com|gitlab\.com|bitbucket\.org)|no-?reply\@(?:anthropic\.com|github\.com))$/;
        next if $domain =~ /(?:^|\.)(?:example\.(?:com|org|net)|invalid|test|example|localhost)$/;
        $why{"an email address"} = 1;
        last;
      }
      push @found, "$where: " . join(", ", sort keys %why) if %why;
    }
    print join("\n", @found);
  ' "$values_file"
  status=$?
  rm -f "$values_file"
  return "$status"
}

file_has_metadata() {
  blob="$(mktemp)"
  if ! git show ":$1" > "$blob"; then
    rm -f "$blob"
    return 0
  fi
  status=0
  perl -e '
    local $/;
    my $data = <STDIN>;
    my $name = lc $ARGV[0];
    if ($name =~ /\.pdf$/) {
      exit 0 if $data =~ m{/(?:Author|Creator|Producer|CreationDate|ModDate|Metadata|ObjStm)\b};
    } elsif ($name =~ /\.png$/) {
      exit 0 if $data =~ /(?:tEXt|zTXt|iTXt|tIME|eXIf)/;
    } elsif ($name =~ /\.tiff?$/) {
      exit 0;
    } elsif ($name =~ /\.webp$/) {
      exit 0 if $data =~ /EXIF|XMP /;
    } elsif ($name =~ /\.jpe?g$/) {
      exit 0 if $data =~ /Exif\0\0|<x:xmpmeta|GPSInfo|Photoshop 3\.0|\xFF\xFE/;
    } else {
      exit 0 if $data =~ /Exif\0\0|<x:xmpmeta|XMP DataXMP|GPSInfo/;
    }
    exit 1;
  ' "$1" < "$blob" || status=$?
  rm -f "$blob"
  return "$status"
}

check_sensitive() {
  scan_dir="$(mktemp -d)"
  added_lines > "$scan_dir/added.tsv" || {
    rm -rf "$scan_dir"
    fail "could not read the staged change" 2
  }
  printf '%s\n' "$COMMIT_MESSAGE" | perl -ne 'chomp; print "commit message\t$.\t$_\n"' >> "$scan_dir/added.tsv"
  perl -ne 'my @fields = split /\t/, $_, 3; print $fields[2] // "\n"' "$scan_dir/added.tsv" > "$scan_dir/added.txt" ||
    fail "could not prepare the staged change for gitleaks" 2
  printf '[extend]\nuseDefault = true\n' > "$scan_dir/gitleaks.toml"
  status=0
  (cd "$scan_dir" && gitleaks stdin --no-banner --no-color --redact --ignore-gitleaks-allow \
    --config "$scan_dir/gitleaks.toml" --gitleaks-ignore-path "$scan_dir" --log-level error \
    --report-format json --report-path "$scan_dir/report.json" < "$scan_dir/added.txt") || status=$?
  if [ "$status" -ne 0 ]; then
    where="$(perl -MJSON::PP -e '
      open my $places, "<", $ARGV[0] or die;
      my @place = map { my ($file, $line) = split /\t/; "$file:$line" } <$places>;
      open my $report, "<", $ARGV[1] or exit 0;
      local $/;
      my $findings = eval { JSON::PP->new->decode(<$report>) } // [];
      print "$place[$_->{StartLine} - 1]: $_->{RuleID}\n" for @$findings;
    ' "$scan_dir/added.tsv" "$scan_dir/report.json" 2>/dev/null || true)"
    rm -rf "$scan_dir"
    [ -n "$where" ] || where="(gitleaks did not say where; it may have failed to run)"
    fail "gitleaks found secrets in the staged change:
$where"
  fi
  added="$(perl -ne 'my ($file, $line, $text) = split /\t/, $_, 3; print "$file:$line\t$text"' "$scan_dir/added.tsv")"
  rm -rf "$scan_dir"
  paths="$(staged_paths)"
  quoted="$(printf '%s\n' "$paths" | grep '^"' || true)"
  [ -z "$quoted" ] || fail "rename these files; their names have characters the gate cannot check:
$quoted"
  names="$(printf '%s\n' "$paths" | perl -ne 'chomp; print "$_ (file name)\t$_\n" if length')"
  values_status=0
  found="$(printf '%s\n%s\n' "$added" "$names" | sensitive_lines)" || values_status=$?
  [ "$values_status" -eq 0 ] || fail "could not collect this machine's details to check against" 2
  [ -z "$found" ] || fail "the staged change or the message contains personal or local details:
$found"
  forbidden="$(printf '%s\n' "$paths" | grep -E '(^|/)\.env($|\.)|(^|/)local/|\.(pem|p12|pfx|key)$|(^|/)id_(rsa|ed25519|ecdsa)' || true)"
  [ -z "$forbidden" ] || fail "these files must never be committed:
$forbidden"
  with_metadata="$(printf '%s\n' "$paths" | grep -iE '[.](jpe?g|png|heic|tiff?|webp|gif|pdf)$' | while IFS= read -r path; do
    if file_has_metadata "$path"; then
      printf '%s\n' "$path"
    fi
  done || true)"
  [ -z "$with_metadata" ] || fail "strip the metadata from these files before committing them:
$with_metadata"
  archive_entries="$(printf '%s\n' "$paths" | grep -iE '[.](tgz|tar|tar[.]gz|zip)$' | while IFS= read -r path; do
    listing="$(git show ":$path" | tar -tvf - 2>/dev/null)" || listing="unreadable archive"
    printf '%s\n' "$listing" | GATE_ARCHIVE="$path" perl -ne 'chomp; print "$ENV{GATE_ARCHIVE} (archive entry)\t$_\n"'
  done || true)"
  if [ -n "$archive_entries" ]; then
    unreadable="$(printf '%s\n' "$archive_entries" | grep '	unreadable archive$' || true)"
    [ -z "$unreadable" ] || fail "the gate could not list the files in these archives:
$unreadable"
    found="$(printf '%s\n' "$archive_entries" | sensitive_lines)" || fail "could not collect this machine's details to check against" 2
    [ -z "$found" ] || fail "these archives record personal or local details, such as your username as the file owner; rebuild them with --uid 0 --gid 0 --uname '' --gname '' and fixed times:
$found"
  fi
}