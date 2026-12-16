#!/usr/bin/perl
use strict;
use warnings;

my %skip = map { $_ => 1 } split /\n/, ($ENV{GATE_SKIPPED} // "");
my (%added, @order);
while (my $entry = <STDIN>) {
  chomp $entry;
  my ($file, $number, $text) = split /\t/, $entry, 3;
  next unless defined $text && !$skip{$file};
  push @order, $file unless $added{$file};
  $added{$file}{$number} = $text;
}
for my $file (@order) {
  my $family = family($file) or next;
  open my $blob, "-|", "git", "show", ":$file" or die "could not read $file";
  local $/;
  my $source = <$blob> // "";
  close $blob or die "could not read $file";
  my $comments = comment_lines($family, $file, $source);
  for my $number (sort { $a <=> $b } keys %{ $added{$file} }) {
    print "$file:$number: $added{$file}{$number}\n" if $comments->{$number};
  }
}

sub family {
  my ($file) = @_;
  my ($base) = $file =~ m{([^/]+)$};
  my ($ext) = $base =~ /\.([A-Za-z0-9]+)$/;
  $ext = lc($ext // "");
  return "rust" if $ext eq "rs";
  return "clike" if $ext =~ /^(?:ts|tsx|js|jsx|mjs|cjs|go|swift|c|h|cc|cpp|hpp|java|kt|css|scss)$/;
  return "shell" if $ext =~ /^(?:sh|bash|zsh)$/ || $base =~ /^(?:Dockerfile|Containerfile)(?:\..*)?$/;
  return "hash" if $ext =~ /^(?:py|rb|pl|pm|toml|yml|yaml|cfg|gitignore|dockerignore)$/;
  return "powershell" if $ext =~ /^(?:ps1|psm1)$/;
  return "sql" if $ext eq "sql";
  return "surql" if $ext eq "surql";
  return "markup" if $ext =~ /^(?:html|htm|svelte|vue|mjml|svg|xml)$/;
  return "tla" if $ext eq "tla";
  return undef;
}

sub allowed_directive {
  my ($text) = @_;
  return $text =~ m{^(?://|/\*|#)\s*(?:eslint|\@ts-|prettier-ignore|biome-ignore|shellcheck|noqa|type:|pragma|pylint:|rubocop:)};
}

sub comment_lines {
  my ($family, $file, $source) = @_;
  my $script = $file =~ /\.(?:ts|tsx|js|jsx|mjs|cjs)$/;
  my $perl = $file =~ /\.(?:pl|pm)$/;
  my %lines;
  my $line = 1;
  my $length = length $source;
  my $i = 0;
  my $at_line_start = 1;
  my $mark = sub { my ($from, $to) = @_; for my $n ($from .. $to) { $lines{$n} = 1 } };
  my $newlines = sub { my ($text) = @_; return ($text =~ tr/\n//) };
  my @heredocs;
  my $at = sub { my ($pattern) = @_; pos($source) = $i; return $source =~ /\G$pattern/gc ? substr($source, $i, pos($source) - $i) : undef };
  while ($i < $length) {
    my $char = substr($source, $i, 1);
    if ($char eq "\n") {
      $line++;
      $i++;
      $at_line_start = 1;
      if (@heredocs) {
        my $word = shift @heredocs;
        if (substr($source, $i) =~ /\A(.*?\n?)^\t*\Q$word\E[ \t]*(?:\n|\z)/ms) {
          my $body = $1;
          $line += $newlines->($body);
          $i += length $body;
        }
        @heredocs = ();
      }
      next;
    }
    my $start_of_word = $at_line_start || substr($source, $i - 1, 1) =~ /\s/;
    $at_line_start = 0 unless $char =~ /[ \t]/;
    if ($family eq "rust" || $family eq "clike") {
      if ($script && $char eq "/" && substr($source, $i + 1, 1) !~ m{[/*]}) {
        my $start = $i > 40 ? $i - 40 : 0;
        my $before = substr($source, $start, $i - $start);
        if ($before =~ /(?:^|[(,=:\[!&|?{};+\-*%<>~^]|\breturn|\btypeof)\s*\z/) {
          if (defined(my $m = $at->(qr{/(?:\\.|\[(?:\\.|[^\]\\\n])*\]|[^/\\\n])+/[A-Za-z]*}))) {
            $i += length $m;
            next;
          }
        }
      }
      if (defined(my $m = $at->(qr{//[^\n]*}))) {
        my $text = $m;
        $lines{$line} = 1 unless allowed_directive($text) || ($family eq "rust" && $text =~ m{^//[/!](?!/)});
        $i += length $text;
        next;
      }
      if (defined(my $m = $at->(qr{/\*.*?(?:\*/|\z)}s))) {
        my $text = $m;
        $mark->($line, $line + $newlines->($text)) unless allowed_directive($text);
        $line += $newlines->($text);
        $i += length $text;
        next;
      }
      if ($family eq "rust" && ($i == 0 || substr($source, $i - 1, 1) !~ /\w/) && defined(my $open = $at->(qr{b?r#*"}))) {
        (my $hashes = $open) =~ s/[^#]//g;
        if (defined(my $m = $at->(qr{b?r\Q$hashes\E".*?"\Q$hashes\E}s))) {
          $line += $newlines->($m);
          $i += length $m;
          next;
        }
      }
      if ($char eq "\"" || ($char eq "\x60" && $family eq "clike") || ($char eq "\x27" && $family eq "clike")) {
        my $quote = quotemeta $char;
        if (defined(my $m = $at->(qr{$quote(?:[^\\$quote]|\\.)*(?:$quote|\z)}s))) {
          $line += $newlines->($m);
          $i += length $m;
          next;
        }
      }
      if ($family eq "rust" && $char eq "\x27" && defined(my $m = $at->(qr{\x27(?:[^\\\x27\n]|\\[^\n]{1,10}?)\x27}))) {
        $i += length $m;
        next;
      }
    } elsif ($family eq "shell" || $family eq "hash" || $family eq "powershell") {
      if ($perl && ($i == 0 || substr($source, $i - 1, 1) eq "\n") && $char eq "=" && defined(my $m = $at->(qr{=[A-Za-z].*?(?:^=cut\b[^\n]*|\z)}ms))) {
        $mark->($line, $line + $newlines->($m));
        $line += $newlines->($m);
        $i += length $m;
        next;
      }
      if ($family eq "powershell" && defined(my $m = $at->(qr{<#.*?(?:#>|\z)}s))) {
        $mark->($line, $line + $newlines->($m));
        $line += $newlines->($m);
        $i += length $m;
        next;
      }
      if ($char eq "#" && $start_of_word) {
        my $text = $at->(qr{#[^\n]*});
        my $shebang = $line == 1 && $i == 0 && $text =~ /^#!/;
        $lines{$line} = 1 unless $shebang || allowed_directive($text);
        $i += length $text;
        next;
      }
      if ($family eq "shell" && defined(my $m = $at->(qr{<<-?\s*([\x27"]?)([A-Za-z_][A-Za-z0-9_]*)\1}))) {
        my ($word) = $m =~ /([A-Za-z_][A-Za-z0-9_]*)[\x27"]?$/;
        push @heredocs, $word;
        $i += length $m;
        next;
      }
      if (defined(my $m = $at->(qr{("""|\x27\x27\x27).*?(?:\1|\z)}s)) && $family eq "hash") {
        $line += $newlines->($m);
        $i += length $m;
        next;
      }
      if ($char eq "\"" && defined(my $m = $at->(qr{"(?:[^\\"]|\\.)*(?:"|\z)}s))) {
        $line += $newlines->($m);
        $i += length $m;
        next;
      }
      if ($char eq "\x27" && defined(my $m = $at->(qr{\x27[^\x27]*(?:\x27|\z)}s))) {
        $line += $newlines->($m);
        $i += length $m;
        next;
      }
    } elsif ($family eq "sql" || $family eq "surql") {
      my $sql_comment = $at->(qr{(?:--|//)[^\n]*});
      if (defined $sql_comment && ($family eq "surql" || substr($sql_comment, 0, 2) eq "--")) {
        my $m = $sql_comment;
        $lines{$line} = 1;
        $i += length $m;
        next;
      }
      if ($family eq "surql" && $char eq "#" && $start_of_word) {
        my $m = $at->(qr{#[^\n]*});
        $lines{$line} = 1;
        $i += length $m;
        next;
      }
      if (defined(my $m = $at->(qr{/\*.*?(?:\*/|\z)}s))) {
        $mark->($line, $line + $newlines->($m));
        $line += $newlines->($m);
        $i += length $m;
        next;
      }
      if ($char =~ /["\x27]/) {
        my $quote = quotemeta $char;
        if (defined(my $m = $at->(qr{$quote(?:[^\\$quote]|\\.|$quote$quote)*(?:$quote|\z)}s))) {
          $line += $newlines->($m);
          $i += length $m;
          next;
        }
      }
    } elsif ($family eq "markup") {
      if (defined(my $m = $at->(qr{<!--.*?(?:-->|\z)}s))) {
        $mark->($line, $line + $newlines->($m));
        $line += $newlines->($m);
        $i += length $m;
        next;
      }
    } elsif ($family eq "tla") {
      if (defined(my $m = $at->(qr{\\\*[^\n]*}))) {
        $lines{$line} = 1;
        $i += length $m;
        next;
      }
      if (defined(my $m = $at->(qr{\(\*.*?(?:\*\)|\z)}s))) {
        $mark->($line, $line + $newlines->($m));
        $line += $newlines->($m);
        $i += length $m;
        next;
      }
      if ($char eq "\"" && defined(my $m = $at->(qr{"(?:[^\\"]|\\.)*(?:"|\z)}s))) {
        $line += $newlines->($m);
        $i += length $m;
        next;
      }
    }
    $i++;
  }
  return \%lines;
}