//! Scripts that behave like the version managers they stand in for.
//!
//! Each script reads the same version files as the real manager, fails where the real
//! one fails, and offers no command that the real one doesn't have. In a script,
//! @LOG@ records the call, and @INSTALL@ puts `$program` in the folder `$folder`.

/// The version that stands for the newest one.
pub const NEWEST: &str = "9.9.9";
/// The version that stands for the newest one with long-term support.
pub const LTS: &str = "8.8.8";

const PROGRAMS: &str = r#"
program_of() { case "$1" in python) echo python3 ;; erlang) echo erl ;; nodejs) echo node ;; *) echo "$1" ;; esac; }
first_line() { [ -f "$1" ] || return 1; read -r line < "$1" || [ -n "$line" ] || return 1; echo "$line"; }
listed() {
  [ -f .tool-versions ] || return 1
  while read -r name version; do
    if [ "$name" = "$1" ]; then echo "$version"; return 0; fi
  done < .tool-versions
  return 1
}
"#;

const MISE: &str = r#"
installs="$HOME/.local/share/mise/installs"
enabled() {
  case ",${MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS-}," in *",$1,"*) return 0 ;; esac
  [ -z "${MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS+set}" ] || return 1
  case "$(cat "$HOME/.config/mise-enabled" 2>/dev/null)" in *"\"$1\""*) return 0 ;; esac
  return 1
}
configured() {
  [ -f mise.toml ] || return 1
  while IFS= read -r line; do
    case "$line" in "$1 = "*) line="${line#*\"}"; echo "${line%\"}"; return 0 ;; esac
  done < mise.toml
  return 1
}
selected() {
  configured "$1" && return 0
  listed "$1" && return 0
  enabled "$1" || return 1
  first_line ".$1-version" && return 0
  [ "$1" = node ] && first_line .nvmrc
}
version_of() {
  case "$1" in
    *@latest) echo @NEWEST@ ;;
    *@*) echo "${1#*@}" ;;
    *) selected "$1" || echo @NEWEST@ ;;
  esac
}
command="${1-}"
case "$command" in
  install)
    @LOG@
    shift
    for spec in "$@"; do
      tool="${spec%%@*}"
      version="$(version_of "$spec")"
      program="$(program_of "$tool")"
      folder="$installs/$tool/$version/bin"
      @INSTALL@
    done ;;
  which)
    shift
    spec=""
    wanted=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --tool=*) spec="${1#--tool=}" ;;
        --tool | -t) spec="$2"; shift ;;
        *) wanted="$1" ;;
      esac
      shift
    done
    for tool in ruby node python erlang elixir php; do
      [ "$(program_of "$tool")" = "$wanted" ] || continue
      if [ -n "$spec" ]; then version="$(version_of "$spec")"; else version="$(selected "$tool")" || exit 1; fi
      [ -x "$installs/$tool/$version/bin/$wanted" ] || exit 1
      echo "$installs/$tool/$version/bin/$wanted"
      exit 0
    done
    exit 1 ;;
  where)
    folder="$installs/${2%%@*}/$(version_of "$2")"
    [ -d "$folder" ] || exit 1
    echo "$folder" ;;
  ls | current)
    shift
    json=""
    tool=""
    for argument in "$@"; do
      case "$argument" in --json | -J) json=yes ;; -*) ;; *) tool="$argument" ;; esac
    done
    version="$(selected "$tool")" || version=""
    if [ -n "$json" ]; then
      if [ -n "$version" ]; then echo "[{\"version\": \"$version\"}]"; else echo "[]"; fi
    elif [ -n "$version" ]; then
      if [ "$command" = ls ]; then echo "$tool $version"; else echo "$version"; fi
    fi ;;
  settings)
    if [ -n "${MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS+set}" ]; then
      echo "[\"$(echo "$MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS")\"]"
    else
      cat "$HOME/.config/mise-enabled" 2>/dev/null || echo "[]"
    fi ;;
  --version) ;;
  *) exit 2 ;;
esac
"#;

const RBENV: &str = r#"
program=@PROGRAM@
version="$(first_line @VERSION_FILE@)" || version=""
folder="$HOME/@ROOT@/versions/$version/bin"
case "${1-}" in
  install) @LOG@; [ -n "$version" ] || exit 1; @INSTALL@ ;;
  which) [ -n "$version" ] && [ -x "$folder/$2" ] && echo "$folder/$2" ;;
  --version) ;;
  *) exit 2 ;;
esac
"#;

const VOLTA: &str = r#"
program=node
images="$HOME/.volta/tools/image/node"
case "${1-}" in
  install)
    @LOG@
    case "$2" in node | node@lts) version=@LTS@ ;; node@latest) version=@NEWEST@ ;; *) version="${2#node@}" ;; esac
    folder="$images/$version/bin"
    @INSTALL@
    mkdir -p "$HOME/.volta"
    echo "$version" > "$HOME/.volta/default" ;;
  which)
    version="$(first_line "$HOME/.volta/default")" || exit 1
    [ -x "$images/$version/bin/$2" ] || exit 1
    echo "$images/$version/bin/$2" ;;
  --version) ;;
  *) exit 2 ;;
esac
"#;

const FNM: &str = r#"
program=node
version="$(first_line .node-version || first_line .nvmrc)" || version=""
command="${1-}"
case "$command" in
  install) @LOG@ ;;
  exec)
    shift
    while [ $# -gt 0 ]; do
      case "$1" in --using=*) version="${1#--using=}" ;; --) shift; break ;; *) break ;; esac
      shift
    done ;;
  --version) exit 0 ;;
  *) exit 2 ;;
esac
[ -n "$version" ] || exit 1
folder="$HOME/.local/share/fnm/node-versions/v${version#v}/installation/bin"
if [ "$command" = install ]; then
  @INSTALL@
else
  [ -x "$folder/node" ] || exit 1
  PATH="$folder:$PATH" "$@"
fi
"#;

const NVM: &str = r#"
program=node
command="${1-}"
version="${2-}"
case "$command" in
  install | which)
    [ "$command" = which ] || @LOG@
    [ -n "$version" ] || version="$(first_line .nvmrc)" || exit 127
    [ "$version" != node ] || version=@NEWEST@
    folder="$HOME/.nvm/versions/node/v${version#v}/bin"
    if [ "$command" = install ]; then
      @INSTALL@
    else
      [ -x "$folder/node" ] || exit 1
      echo "$folder/node"
    fi ;;
  --version) ;;
  *) exit 127 ;;
esac
"#;

const ASDF: &str = r#"
installs="$HOME/.asdf/installs"
case "${1-}" in
  plugin) @LOG@ ;;
  install)
    @LOG@
    version="${3-}"
    [ -n "$version" ] || version="$(listed "$2")" || exit 1
    program="$(program_of "$2")"
    folder="$installs/$2/$version/bin"
    @INSTALL@ ;;
  which)
    for tool in ruby nodejs python erlang elixir php; do
      [ "$(program_of "$tool")" = "$2" ] || continue
      version="$(listed "$tool")" || exit 1
      [ -x "$installs/$tool/$version/bin/$2" ] || exit 1
      echo "$installs/$tool/$version/bin/$2"
      exit 0
    done
    exit 1 ;;
  --version) ;;
  *) exit 2 ;;
esac
"#;

/// Return the script of a version manager, in which `install` replaces @INSTALL@.
pub fn script(manager: &str, install: &str) -> String {
    let script = match manager {
        "mise" => MISE.to_string(),
        "volta" => VOLTA.to_string(),
        "fnm" => FNM.to_string(),
        "nvm" => NVM.to_string(),
        "asdf" => ASDF.to_string(),
        "rbenv" => one_language("ruby", ".ruby-version", ".rbenv"),
        "pyenv" => one_language("python3", ".python-version", ".pyenv"),
        _ => panic!("no stand-in for {manager}"),
    };
    format!("{PROGRAMS}{script}")
        .replace("@INSTALL@", install)
        .replace("@NEWEST@", NEWEST)
        .replace("@LTS@", LTS)
}

fn one_language(program: &str, version_file: &str, root: &str) -> String {
    RBENV
        .replace("@PROGRAM@", program)
        .replace("@VERSION_FILE@", version_file)
        .replace("@ROOT@", root)
}
