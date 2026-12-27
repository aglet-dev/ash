//! What a command is for, as far as its words tell. `ash again` without a number
//! goes on with a build or a test, and with nothing else.
//!
//! Nobody can know every tool, so this mostly goes by the words that people use for
//! the same things everywhere: `cargo test`, `npm run test:unit`, `make check` and
//! `./run-tests.sh` all have one of them. What has none is `Unknown`, and no guess.

use std::path::Path;

use crate::cmdline::{Script, Simple, Step};
use crate::text::Text;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Purpose {
    /// It only looks at something, or it prepares something, such as `ls` or `npm
    /// install`.
    Other,
    Unknown,
    /// A build, a test, a check or a linter.
    Check,
    /// It changes something that a second time would change once more, or that
    /// belongs to others, such as `git push` or `sed -i`.
    Act,
}
use Purpose::{Act, Check, Other, Unknown};

/// Of a pipeline.
pub fn of_step(step: &Step) -> Purpose {
    step.commands.iter().map(of).max().unwrap_or(Other)
}

pub fn of(command: &Simple) -> Purpose {
    if let Some(text) = &command.shell {
        return of_text(&text.shown());
    }
    let words: Vec<String> = command.argv.iter().map(shown).collect();
    of_words(&words.iter().map(String::as_str).collect::<Vec<_>>())
}

fn shown(text: &Text) -> String {
    text.shown().into_owned()
}

/// What to call it in a few words, such as `git push`.
pub fn title(command: &Simple) -> String {
    let words: Vec<String> = command.argv.iter().map(shown).collect();
    title_of(&words.iter().map(String::as_str).collect::<Vec<_>>())
}

fn title_of(words: &[&str]) -> String {
    let is_verb = |word: &str| {
        let is_plain = word.chars().all(|c| c.is_ascii_lowercase() || c == '-');
        is_plain && !word.starts_with('-')
    };
    match words {
        [program, verb, ..] if is_verb(verb) => format!("{program} {verb}"),
        [program, ..] => (*program).to_owned(),
        [] => String::new(),
    }
}

/// Of a text for the shell as a whole.
fn of_text(text: &str) -> Purpose {
    if let Some(outline) = Script::outline(text).filter(|_| cfg!(unix)) {
        return outline.steps.iter().map(of_step).max().unwrap_or(Other);
    }
    let all = all_of_text(text).into_iter();
    all.map(|(purpose, _)| purpose).max().unwrap_or(Other)
}

/// Of each command in a text for the shell that is no list of commands, with what to
/// call it.
pub fn all_of_text(text: &str) -> Vec<(Purpose, String)> {
    const KEYWORDS: [&str; 9] = [
        "do", "then", "else", "elif", "if", "while", "until", "!", "exec",
    ];
    let text = without_documents(text);
    let parts = text.split(['\n', ';', '|', '&', '(', ')', '{', '}', '`']);
    let words = parts.map(|part| {
        let words = part.split_whitespace();
        let words = words.map(|word| word.trim_matches(['"', '\'']));
        let is_before =
            |word: &&str| word.is_empty() || KEYWORDS.contains(word) || is_assignment(word);
        words.skip_while(is_before).collect::<Vec<_>>()
    });
    let is_command = |words: &Vec<&str>| {
        let first = words.first();
        first.is_some_and(|first| {
            !first.starts_with('#') && !["for", "case", "done", "fi", "esac"].contains(first)
        })
    };
    let words = words.filter(is_command);
    words
        .map(|words| (of_words(&words), title_of(&words)))
        .collect()
}

/// Takes out what stands in `<<EOF`, which is no command.
fn without_documents(text: &str) -> String {
    let mut kept = String::new();
    let mut end: Option<String> = None;
    for line in text.lines() {
        if let Some(word) = &end {
            if line.trim_start_matches('\t') == word {
                end = None;
            }
            continue;
        }
        kept += line;
        kept.push('\n');
        if let Some((_, rest)) = line
            .split_once("<<")
            .filter(|(_, rest)| !rest.starts_with('<'))
        {
            let rest = rest.trim_start_matches('-').trim_start();
            let word = rest.split(|c: char| c.is_whitespace() || ";|&)".contains(c));
            let word = word.map(|word| word.trim_matches(['"', '\'', '\\'])).next();
            end = word.filter(|word| !word.is_empty()).map(str::to_owned);
        }
    }
    kept
}

fn is_assignment(word: &str) -> bool {
    let name = word.split_once('=').map(|(name, _)| name);
    name.is_some_and(crate::cmdline::is_variable)
}

// ----- Names -----

/// The words of a name, such as `test` and `unit` of `test:unit`, `testUnit` and
/// `test_unit.sh`.
fn parts(name: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut was_lower = false;
    for c in name.chars() {
        if !c.is_alphanumeric() || (c.is_uppercase() && was_lower) {
            parts.push(String::new());
        }
        was_lower = c.is_lowercase();
        if c.is_alphanumeric() {
            let last = parts.last_mut().expect("there is always one");
            last.extend(c.to_lowercase());
        }
    }
    parts.retain(|part| !part.is_empty());
    parts
}

const CHECKS: &str = " analyse analyze assemble bench benches benchmark build builds bundle check \
    checks clippy compile compiles coverage cover credo dialyzer doc doctest e2e integration lint \
    linter linters linting lints nextest package regression sanity smoke spec specs test tested \
    testing tests tsc typecheck typechecks unit validate verify vet ";
const ACTS: &str = " announce deploy deploys notify publish push send ship upload ";
const OTHERS: &str = " add clean clone config dev down drop env exec fetch fmt format help info \
    init install kill list login logs ls migrate migration new outdated preview ps pull release \
    remove reset restart search seed serve server setup show start status stop sync uninstall up \
    update upgrade version watch ";

/// Those of `OTHERS` that nothing can turn into a check.
const RISKY: &str = " drop kill migrate migration remove reset restart seed stop uninstall ";

/// Whether a list of words has this one.
fn has(list: &str, word: &str) -> bool {
    let is_there = |(at, _): (usize, &str)| {
        let around = [
            list[..at].ends_with(' '),
            list[at + word.len()..].starts_with(' '),
        ];
        around == [true, true]
    };
    !word.is_empty() && list.match_indices(word).any(is_there)
}

fn is_check(part: &str) -> bool {
    const NO: &str = " attest checklist contest fastest greatest latest newest oldest protest \
        testimonials testnet ";
    let is_joined = ["test", "tests", "check", "lint", "build"]
        .iter()
        .any(|end| part.ends_with(end));
    has(CHECKS, part) || ((is_joined || part.starts_with("test")) && !has(NO, part))
}

/// What the name of a program, a script or a task says.
fn judge(name: &str) -> Purpose {
    let parts = parts(name);
    let any = |is: &dyn Fn(&str) -> bool| parts.iter().any(|part| is(part));
    // `assembleRelease` only builds one.
    let is_release = parts.first().is_some_and(|part| part == "release")
        && parts[1..]
            .iter()
            .all(|part| has(" js mjs py rb sh ts ", part));
    if is_release || any(&|part| has(ACTS, part)) {
        Act
    } else if any(&is_check) {
        Check
    } else if any(&|part| has(OTHERS, part)) {
        Other
    } else {
        Unknown
    }
}

/// What the names say together, for tools that do several things at once.
fn judge_all<'a>(names: impl IntoIterator<Item = &'a str>) -> Purpose {
    names.into_iter().map(judge).max().unwrap_or(Unknown)
}

// ----- Programs -----

/// Tools that do nothing else, and whose name has none of the words.
const CHECKERS: &str = " ava bats biome busted c++ cc clang clang++ clang-tidy cmake cppcheck \
    ctest cucumber cypress detekt esbuild eslint flake8 g++ gcc ghc golint hadolint javac jest \
    karma ktlint latexmk luacheck mocha msbuild mypy ninja nose2 nox phpcs phpstan phpunit playwright \
    pre-commit prove psalm pylint pyre pyright revive rollup rspec rubocop ruff rustc samu \
    shellcheck standard stylelint swiftc tap tflint tox tslint vitest vue-tsc webpack xcodebuild \
    xo zizmor meson ";
/// Tools that only look, or that prepare or tidy up.
const LOOKERS: &str = " [ apk apt apt-get awk basename bat brew bzip2 cat cd chmod chown cmp comm \
    cp createdb curl cut date dd df diff dig dirname dnf dropdb du echo egrep eval export false fd \
    file find fgrep free gem getent gpg grep gunzip gzip head hexdump host hostname id ifconfig ip \
    jobs jq kill killall ldd less ln locate ls lsof man md5sum mkdir mktemp more mv nc netstat nl \
    nm nproc nslookup objdump od open otool paste ping pip pip3 pkill popd printenv printf ps \
    pushd pwd read readlink realpath rg rm rmdir sed seq set sha1sum sha256sum shasum sleep sort \
    source split ss stat strings strip tac tail tar tee test top touch tr tree true type ulimit \
    umask uname uniq unset unxz unzip uptime wait watch wc wget which who whoami whereis xxd xz \
    yes yq zcat zip zstd . : ";
/// Programs that start another one, whose words follow, with the options that take
/// a value.
const STARTERS: [(&str, &str); 25] = [
    ("bunx", ""),
    ("caffeinate", " -t -w "),
    ("command", ""),
    ("cross-env", ""),
    ("doas", " -u -C "),
    ("dotenv", " -e -f "),
    ("env", " -u -C -S --unset --chdir "),
    ("exec", " -a "),
    ("gtime", " -f -o "),
    ("gtimeout", " -k -s --kill-after --signal "),
    ("ionice", " -c -n -p "),
    ("nice", " -n "),
    ("nohup", ""),
    ("npx", " -p --package "),
    ("parallel", " -j "),
    ("pnpx", " --package "),
    ("setsid", ""),
    ("stdbuf", " -i -o -e "),
    ("sudo", " -u -g -h -p -C "),
    ("time", " -f -o "),
    ("timeout", " -k -s --kill-after --signal "),
    ("unbuffer", ""),
    ("uvx", " --from --with --python -p "),
    ("xargs", " -n -P -I -L -d -a -s -E "),
    ("xvfb-run", " -n -s -e -f -p "),
];
/// The same for programs that do so after one of these words.
const RUNNERS: &str = " bundle conda direnv hatch micromamba mise nix-shell npm pdm pipenv pipx \
    pixi pnpm poetry rye uv yarn ";
/// Tools with tasks of a project, of which one call can have several.
const TASKERS: &str = " ant bazel bazelisk buck buck2 doit grunt gulp inv invoke just lein lerna \
    mage mill moon nx rake sbt task turbo ";
/// They run scripts, or a module with `-m`.
const INTERPRETERS: &str = " bash dash fish ksh node nodejs perl php pypy pypy3 python python2 \
    python3 ruby sh ts-node tsx zsh ";
/// Options before the word that says what is to be done, with a value.
const VALUES: &str = " -C -F -P -b -c -f -j -p -pl -s -w -x --config --context --cwd --dir \
    --directory --env-file --exclude-task --file --filter --git-dir --justfile --makefile \
    --manifest-path --namespace --prefix --profile --project --project-dir --project-name \
    --repository -R --target-dir --work-tree --working-directory --workspace-root workspace ";

fn is_option(word: &str) -> bool {
    word.starts_with(['-', '+'])
}

/// The words that are no options, without the values of those that are known.
fn plain<'a>(words: &[&'a str], values: &str) -> Vec<&'a str> {
    let mut plain = Vec::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        if has(values, word) {
            words.next();
        } else if !is_option(word) && !is_assignment(word) {
            plain.push(*word);
        }
    }
    plain
}

/// What follows the options of a program that starts another one.
fn after_options<'a, 'b>(words: &'a [&'b str], values: &str) -> &'a [&'b str] {
    let mut at = 0;
    while let Some(word) = words.get(at) {
        match *word {
            "--" => return &words[at + 1..],
            word if has(values, word) => at += 2,
            word if is_option(word) || is_assignment(word) => at += 1,
            _ => break,
        }
    }
    words.get(at..).unwrap_or_default()
}

fn of_words(words: &[&str]) -> Purpose {
    let Some((program, args)) = words.split_first() else {
        return Other;
    };
    let file = Path::new(program)
        .file_name()
        .and_then(|name| name.to_str());
    let name = file.unwrap_or_default();
    let name = name.strip_suffix(".exe").unwrap_or(name);
    if let Some((_, values)) = STARTERS.iter().find(|(starter, _)| *starter == name) {
        let mut rest = after_options(args, values);
        if ["timeout", "gtimeout"].contains(&name) {
            rest = rest.get(1..).unwrap_or_default();
        }
        return of_words(rest);
    }
    let own = args.iter().take_while(|arg| **arg != "--");
    if own
        .clone()
        .any(|arg| ["--version", "--help", "-version"].contains(arg))
        || (own.count() == 1 && ["-V", "-h"].contains(&args[0]))
    {
        return Other;
    }
    if has(RUNNERS, name) {
        let words = plain(args, VALUES);
        let is_start = |word: &&str| ["exec", "x", "dlx", "run"].contains(word);
        let has_scripts = ["npm", "pnpm", "yarn"].contains(&name);
        if let Some(verb) = words.first().filter(|word| is_start(word))
            && !(has_scripts && *verb == "run")
        {
            let at = args.iter().position(|arg| arg == verb).unwrap_or(0);
            let mut rest = after_options(&args[at + 1..], " -n -p --package --with --extra ");
            if name == "direnv" {
                rest = rest.get(1..).unwrap_or_default();
            }
            // It can be a task of the project, such as `pixi run test`.
            return match rest.first().map(|task| judge(task)) {
                Some(purpose @ (Check | Act)) => purpose,
                _ => of_words(rest),
            };
        }
    }
    if has(INTERPRETERS, name) || name.starts_with("python3.") {
        return of_interpreter(name, args);
    }
    let has_option = |options: &[&str]| args.iter().any(|arg| options.contains(arg));
    let plain = plain(args, VALUES);
    let first = plain.first().copied().unwrap_or_default();
    match name {
        "git" | "jj" | "hg" | "svn" => match has(READS, first) {
            true => Other,
            false => Act,
        },
        "ssh" => {
            let rest = after_options(args, " -p -i -o -l -F -J -L -R -D -b -c -E -W ");
            let command = rest.get(1..).unwrap_or_default().join(" ");
            match command.is_empty() || of_text(&command) != Check {
                true => Act,
                false => Check,
            }
        }
        "scp" | "rsync" | "sftp" | "ftp" | "mail" | "mailx" | "sendmail" | "patch" | "twine" => Act,
        "sed" | "gsed" => {
            let is_in_place = |arg: &&str| arg.starts_with("-i") || arg.starts_with("--in-place");
            match args.iter().any(is_in_place) {
                true => Act,
                false => Other,
            }
        }
        "curl" | "wget" | "http" | "https" | "xh" => {
            let sends = |arg: &&str| {
                ["-d", "-F", "-T"]
                    .iter()
                    .any(|start| arg.starts_with(start))
                    || ["--data", "--form", "--json", "--upload", "--post"]
                        .iter()
                        .any(|start| arg.starts_with(start))
                    || ["POST", "PUT", "PATCH", "DELETE"].iter().any(|end| {
                        arg.trim_start_matches("-X")
                            .trim_start_matches("--request=")
                            == *end
                    })
            };
            match args.iter().any(sends) {
                true => Act,
                false => Other,
            }
        }
        "gh" | "glab" | "kubectl" | "oc" | "helm" | "terraform" | "tofu" | "terragrunt"
        | "pulumi" | "aws" | "gcloud" | "az" | "fly" | "flyctl" | "heroku" | "vercel"
        | "netlify" | "wrangler" | "firebase" | "ansible" | "ansible-playbook" => match first {
            _ if plain.iter().take(2).any(|word| has(READS, word)) => Other,
            "lint" | "validate" | "test" => Check,
            _ => Act,
        },
        "docker" | "podman" | "nerdctl" | "docker-compose" | "docker-buildx" => {
            let is_verb = |word: &&str| !["compose", "buildx", "image", "container"].contains(word);
            let verb = plain.iter().position(is_verb).unwrap_or(0);
            match plain.get(verb).copied().unwrap_or_default() {
                "run" | "exec" => {
                    // The options are many, so this looks for a command behind them.
                    let rest = (verb + 1..plain.len()).map(|at| of_words(&plain[at..]));
                    match rest.max() {
                        Some(Check) => Check,
                        _ => Unknown,
                    }
                }
                _ if has_option(&["--push"]) => Act,
                verb => judge(verb),
            }
        }
        "npm" | "pnpm" | "yarn" | "bun" | "deno" => {
            let is_run = ["run", "run-script", "task"].contains(&first);
            match (is_run, first) {
                (true, _) => match plain.get(1).copied() {
                    None => Other,
                    Some("ci") => Check,
                    Some(task) => judge(task),
                },
                (_, "t" | "tst") => Check,
                (_, "" | "i" | "ci") => Other,
                _ => with_format(judge(first), first, args),
            }
        }
        "make" | "gmake" => {
            let is_run = |target: &&str| ["run"].contains(target);
            match judge_all(plain.iter().copied()) {
                Unknown if !plain.iter().any(is_run) => Check,
                purpose => purpose,
            }
        }
        "mvn" | "mvnw" | "gradle" | "gradlew" => {
            let is_built = |goal: &&str| name.starts_with("mvn") && *goal == "install";
            match judge_all(plain.iter().copied()) {
                Other | Unknown if plain.iter().any(is_built) => Check,
                purpose => purpose,
            }
        }
        "cargo" | "go" | "dotnet" | "swift" | "zig" | "stack" | "cabal" | "dart" | "flutter" => {
            // As in `cargo xtask test`
            let word = match first {
                "xtask" | "make" => plain.get(1).copied().unwrap_or_default(),
                first => first,
            };
            match (name, word) {
                (
                    "cargo",
                    "b" | "t" | "c" | "tarpaulin" | "llvm-cov" | "miri" | "hack" | "deny",
                ) => Check,
                (_, "run" | "r" | "") => Unknown,
                _ => with_format(judge(word), word, args),
            }
        }
        "ruff" | "biome" if first == "format" => with_format(Other, first, args),
        "prettier" | "black" | "isort" | "autopep8" | "yapf" | "clang-format" | "gofmt"
        | "goimports" | "rustfmt" | "shfmt" | "stylua" => with_format(Other, "format", args),
        _ if has(LOOKERS, name) => Other,
        _ if has(CHECKERS, name) => Check,
        _ if has(TASKERS, name) => judge_all(plain.iter().copied().filter(|word| *word != "run")),
        _ => of_file(program, args),
    }
}

/// Commands of tools for versions and for machines that only look.
const READS: &str = " annotate blame cat checks describe diff events get grep help info list \
    log logs ls ls-files ls-remote ls-tree merge-base output plan preview rev-list \
    rev-parse root shortlog show st status template top version view watch whatchanged ";

/// A formatter that only looks is a linter.
fn with_format(purpose: Purpose, word: &str, args: &[&str]) -> Purpose {
    const LOOKS: &str = " --check -check --check-only --diff -d -l --list-different --dry-run \
        --verify-no-changes --lint -lint ";
    let is_format = parts(word)
        .iter()
        .any(|part| ["fmt", "format"].contains(&&**part));
    match is_format && args.iter().any(|arg| has(LOOKS, arg)) {
        true => Check,
        false => purpose,
    }
}

fn of_interpreter(name: &str, args: &[&str]) -> Purpose {
    let is_shell = name.ends_with("sh");
    let mut at = 0;
    while let Some(arg) = args.get(at) {
        match *arg {
            "-m" if name.starts_with("py") => return of_words(&args[at + 1..]),
            "--test" => return Check,
            option if name == "perl" && option.starts_with('-') && option.contains('i') => {
                return Act;
            }
            option if is_shell && is_option(option) && option.contains('c') => {
                return args.get(at + 1).map_or(Unknown, |text| of_text(text));
            }
            "-" => return Unknown,
            "-c" | "-e" | "-r" | "-n" | "-ne" | "-pe" | "-p" if !is_shell => return Unknown,
            option if is_option(option) => at += 1,
            script => return of_file(script, &args[at + 1..]),
        }
    }
    Unknown
}

/// Of a program or a script of which only the name is known, and the first word
/// that it is given, as in `manage.py test`.
fn of_file(path: &str, args: &[&str]) -> Purpose {
    let path = Path::new(path);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let is_of_tests = || {
        let folders = path.parent().into_iter().flat_map(Path::iter);
        let mut folders = folders.map(|folder| folder.to_string_lossy());
        folders.any(|folder| has(" __tests__ spec specs test tests ", &folder))
    };
    match judge(&name) {
        Unknown if is_of_tests() || has(CHECKERS, &name) => Check,
        Other if parts(&name).iter().any(|part| has(RISKY, part)) => Other,
        known @ (Unknown | Other) => match plain(args, VALUES).first().map(|word| judge(word)) {
            Some(Other) | None => known,
            Some(purpose) => purpose,
        },
        purpose => purpose,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(purpose: Purpose, lines: &[&str]) {
        for line in lines {
            let script = Script::parse(line).unwrap_or_else(|_| panic!("{line}"));
            let found = script.steps.iter().map(of_step).max();
            assert_eq!(found, Some(purpose), "{line}");
        }
    }

    #[test]
    fn builds_tests_and_linters() {
        all(
            Check,
            &[
                "cargo test",
                "cargo +nightly test -p a",
                "cargo --manifest-path a/Cargo.toml build",
                "cargo t",
                "cargo clippy -- -D warnings",
                "cargo nextest run",
                "cargo xtask test",
                "cargo fmt --check",
                "cargo test 2>&1 | tail -n 20",
                "RUST_BACKTRACE=1 cargo test",
                "go test ./...",
                "go vet ./...",
                "gofmt -l .",
                "npm test",
                "npm t",
                "npm --prefix web run test:unit -- --watch=false",
                "npm run typecheck",
                "npm run ci",
                "pnpm --filter web test",
                "pnpm exec vitest run",
                "yarn build",
                "yarn workspace web lint",
                "npx tsc --noEmit",
                "npx --yes eslint .",
                "npx playwright test",
                "node --test",
                "node test.js",
                "bun test",
                "deno check a.ts",
                "./node_modules/.bin/jest",
                "python -m pytest -q",
                "python3.12 -m unittest",
                "python3 -m mypy .",
                "python manage.py test",
                "python setup.py build",
                "uv run pytest",
                "uv run --with x python -m pytest",
                "uv run -- ruff check .",
                "poetry run mypy .",
                "bundle exec rspec",
                "tox -e py312",
                "ruff format --check .",
                "black --check .",
                "make",
                "make -j 8",
                "make -C sub all",
                "make x",
                "make clean all",
                "make test VERBOSE=1",
                "just test",
                "just run-tests",
                "just run lint",
                "rake spec",
                "nx run app:build",
                "turbo run lint test",
                "bazel test //...",
                "./gradlew :app:testDebugUnitTest",
                "./gradlew clean assembleRelease",
                "gradle -p sub check -x lint",
                "mvn -q -f a/pom.xml verify",
                "mvn clean install",
                "cmake --build build",
                "gcc a.c -o a",
                "gcc a.c -o a && ./a",
                "dotnet test",
                "swift build",
                "zig build",
                "mix test",
                "composer test",
                "php vendor/bin/phpunit",
                "php artisan test",
                "sh test.sh",
                "bash -e scripts/run-tests.sh",
                "sh tests/all.sh",
                "./check.sh --fast",
                "./x.py test library/std",
                "./dev test",
                "sh -c 'cargo test'",
                "bash -lc 'cd a && npm test'",
                "timeout 60 cargo test",
                "time -p cargo build",
                "env -u X A=1 cargo test",
                "nice -n 5 make",
                "xvfb-run -s '-screen 0 1x1x8' npm test",
                "docker build -t x .",
                "docker compose build web",
                "docker compose run --rm web pytest",
                "docker run --rm -v a:/a img cargo test",
                "ssh -p 22 host 'cd a && cargo test'",
                "terraform validate",
                "golangci-lint run",
                "ls | xargs -n 1 shellcheck",
                "pixi run test",
                "forge test",
            ],
        );
    }

    #[test]
    fn what_only_looks_or_prepares() {
        all(
            Other,
            &[
                "git --version",
                "git status --short",
                "git -C a log -n 3",
                "jj diff",
                "cargo --version",
                "cargo test --help",
                "cargo fmt",
                "cargo install x",
                "npm install",
                "npm ci",
                "npm run format",
                "npm start",
                "npm run dev",
                "npm run",
                "prettier --write .",
                "ruff format .",
                "make clean",
                "make install",
                "ls -la",
                "cat test.log",
                "grep -r test .",
                "rg build | head",
                "echo more >> log.txt",
                "test -f a",
                "rm -rf build",
                "curl -s localhost:8080/health",
                "kubectl get pods",
                "gh pr checks 3",
                "docker ps",
                "docker compose up -d",
                "./gradlew --stop --version",
                "pip install pytest",
                "find . -name test",
                "sh migrate.sh test",
                "node server.js",
            ],
        );
    }

    #[test]
    fn what_must_not_happen_twice() {
        all(
            Act,
            &[
                "git push",
                "git commit -am test",
                "git stash",
                "git -C a checkout main",
                "jj new",
                "cargo publish",
                "npm publish",
                "npm run release",
                "./release.sh build",
                "npm run deploy",
                "make deploy",
                "make test deploy",
                "just publish-docs",
                "./deploy.sh test",
                "sh scripts/build-and-push.sh",
                "docker push x",
                "docker buildx build --push .",
                "gh pr create",
                "kubectl apply -f a.yml",
                "terraform apply",
                "ssh host restart",
                "scp a b:c",
                "curl -X POST localhost/x",
                "curl --data-raw x localhost/x",
                "sed -i s/a/b/ c",
                "perl -pi -e s/a/b/ c",
                "sh -c 'cargo test && git push'",
                "./gradlew publishToMavenLocal",
            ],
        );
    }

    #[test]
    fn what_nobody_can_tell() {
        all(
            Unknown,
            &[
                "sh t.sh",
                "./latest",
                "./run",
                "npm run foo",
                "just foo",
                "just",
                "make run",
                "cargo run -- check",
                "cargo run --bin test",
                "go run ./cmd/x",
                "python main.py",
                "python -c 'x'",
                "node -e 'test()'",
                "docker run --rm img",
                "./target/debug/a in.txt",
            ],
        );
    }

    #[test]
    fn a_text_for_the_shell_that_is_no_list() {
        for (text, expected) in [
            ("for f in a b; do cargo test $f; done", Check),
            ("if [ -f x ]; then npm run build; fi", Check),
            ("for f in tests/*; do echo $f; done", Other),
            ("for f in *; do ./x $f; done", Unknown),
            ("for f in a b; do cargo test $f; done; git push", Act),
            ("python3 - <<'EOF'\ncargo test\ngit push\nEOF", Unknown),
            ("cat <<EOF > a\ntest\nEOF\ncargo test $(cat a)", Check),
        ] {
            assert_eq!(of_text(text), expected, "{text}");
        }
    }
}
