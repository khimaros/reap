## install

### linux (bootstrap installer or existing reap)

install the latest static binary and self-register reap for future updates:

```sh
curl -fsSL https://raw.githubusercontent.com/khimaros/reap/master/install.sh | bash
```

if reap is already installed:

```sh
reap update reap
# or reinstall explicitly:
reap install github.com/khimaros/reap
```

### manual

download the static musl binary for your architecture from the assets below, verify checksums, and place it on PATH:

```sh
sha256sum -c SHA256SUMS --ignore-missing
install -m 0755 reap-v<version>-<target> ~/.local/bin/reap
```

## quick start

```sh
reap --version
reap query github.com/khimaros/reap
reap install github.com/owner/repo
reap update
```
