# banto のワーカーが共通で使う koya プロファイル（作業種別の既定）。
# 中身は koya の mycc プロファイルと同じ（2026-12-06 に写した。下の「koya mycc」からが写し）。
# 全作業種別で1つの永続ホーム（~/.claude）を使うので、ここに入れたスキル・プラグイン・設定は、全ワーカーに効く
# （人が操作する前提のもの、たとえば edit-lock は入れない）。特別なソフトが要る作業種別は、専用のプロファイルを選ぶ。
# banto-agent はイメージに入れず、管理アプリがコンテナの /banto-bin に読み取りだけで渡す。
# banto は Claude Code を直接起動する（headroom wrap は使わない）。
#
# koya mycc: claude-headroom プロファイルと同じ構成 + GitHub CLI (gh) + AWS CLI
#            claude プロファイル + Headroom（コンテキスト圧縮プロキシ）
#            + Go / Java 21（Maven, Gradle）/ Python / gh / AWS CLI v2
#            + session-manager-plugin / hashi / naisen / dohyo
#            + docker-cli / podman-remote（koya run --dood 用）
# https://github.com/chopratejas/headroom
#
# 使い方:
#   koya run mycc -- headroom wrap claude      # プロキシを立ててから Claude Code を起動
#   koya run mycc -- headroom proxy --port 8787 # プロキシだけ動かす
#     （別セッションで ANTHROPIC_BASE_URL=http://localhost:8787 claude）
FROM docker.io/library/golang:latest AS golang
FROM docker.io/library/maven:3-eclipse-temurin-21 AS maven
FROM docker.io/library/gradle:jdk21 AS gradle

FROM localhost/koya/claude

# Python（C 拡張のビルド用に gcc なども入れる）と GitHub CLI (gh)、AWS CLI v2 (awscli2)
# docker-cli・podman-remote は koya run --dood でホストのランタイムを使うためのクライアント
# （--dood は podman のときも DOCKER_HOST を設定するので、docker コマンドはどちらのホストでも使える）
RUN dnf install -y --setopt=install_weak_deps=False \
      python3 python3-pip python3-devel gcc gcc-c++ gh awscli2 tar \
      docker-cli podman-remote \
 && dnf clean all

# Java 21 (JDK) は Temurin を公式イメージから取り込む
# （Fedora は最新の LTS などしか残さず、新しい版では java-21-openjdk パッケージが無い）
COPY --from=maven /opt/java/openjdk /opt/java/openjdk
RUN ln -s /opt/java/openjdk/bin/java /usr/local/bin/java \
 && ln -s /opt/java/openjdk/bin/javac /usr/local/bin/javac

# Go 最新安定版（go プロファイルと同じ入れ方）
COPY --from=golang /usr/local/go /usr/local/go
RUN mkdir -p /go && chmod 0777 /go

# Maven / Gradle は公式イメージから最新版を取り込む（Fedora の gradle パッケージは廃止済み）
COPY --from=maven /usr/share/maven /opt/maven
COPY --from=gradle /opt/gradle /opt/gradle
RUN ln -s /opt/maven/bin/mvn /usr/local/bin/mvn \
 && ln -s /opt/gradle/bin/gradle /usr/local/bin/gradle

ENV GOPATH=/go \
    JAVA_HOME=/opt/java/openjdk \
    MAVEN_HOME=/opt/maven \
    GRADLE_HOME=/opt/gradle \
    PATH=/go/bin:/usr/local/go/bin:$PATH
RUN go version && java -version && mvn -v && gradle --version -q && python3 --version && gh --version && aws --version \
 && docker --version && podman-remote --version

# session-manager-plugin（ECS Exec の端末のやり取りを手元で受け持つ AWS 製のプログラム）と
# hashi（一時的な ECS タスクを踏み台にするコマンド。https://github.com/perorin0418/hashi）
# どちらもビルドのたびに最新版を取ってくる。この行はレイヤーのキャッシュが効くので、
# 新しい版に入れ替えるときは koya build --no-cache mycc で作り直す。
# - session-manager-plugin: AWS の配布元は版ごとのハッシュの一覧を置いていないので、
#   HTTPS（s3.amazonaws.com）で取ったものをそのまま入れる。
# - hashi: 同じリリースの checksums.txt と照合する（hashi self-update と同じ確かめ方）。
#   self-update は /usr/local/bin に書けないので使わず、イメージの作り直しで更新する。
RUN set -eu; \
    case "$(uname -m)" in \
      x86_64)  smp_dir=linux_64bit; hashi_file=hashi-linux-amd64 ;; \
      aarch64) smp_dir=linux_arm64; hashi_file=hashi-linux-arm64 ;; \
      *) echo "unsupported arch: $(uname -m)" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/smp.rpm \
      "https://s3.amazonaws.com/session-manager-downloads/plugin/latest/${smp_dir}/session-manager-plugin.rpm"; \
    dnf install -y /tmp/smp.rpm; \
    dnf clean all; \
    rm -f /tmp/smp.rpm; \
    mkdir /tmp/hashi; \
    base=https://github.com/perorin0418/hashi/releases/latest/download; \
    curl -fsSL -o "/tmp/hashi/${hashi_file}" "${base}/${hashi_file}"; \
    curl -fsSL -o /tmp/hashi/checksums.txt "${base}/checksums.txt"; \
    (cd /tmp/hashi && grep "  ${hashi_file}\$" checksums.txt | sha256sum -c -); \
    install -m 0755 "/tmp/hashi/${hashi_file}" /usr/local/bin/hashi; \
    rm -rf /tmp/hashi; \
    session-manager-plugin --version; \
    hashi version

# naisen（koya の中と外（ホスト）でファイルとコマンドをやり取りするコマンド。https://github.com/perorin0418/naisen）
# ビルドのたびに最新版を取ってくる（新しい版に入れ替えるときは koya build --no-cache mycc）。
# 配布ファイルの名前に版が入る（naisen_<版>_linux_<CPU>.tar.gz）ので、最新のリリースの checksums.txt から
# 名前を決め、同じ checksums.txt と照合してから入れる。ホスト側の naisen も同じ版にそろえて使う。
RUN set -eu; \
    case "$(uname -m)" in \
      x86_64)  naisen_arch=amd64 ;; \
      aarch64) naisen_arch=arm64 ;; \
      *) echo "unsupported arch: $(uname -m)" >&2; exit 1 ;; \
    esac; \
    mkdir /tmp/naisen; \
    cd /tmp/naisen; \
    curl -fsSL -o checksums.txt \
      https://github.com/perorin0418/naisen/releases/latest/download/checksums.txt; \
    line="$(grep -E "  naisen_[^_]+_linux_${naisen_arch}\.tar\.gz\$" checksums.txt)"; \
    naisen_file="${line##* }"; \
    naisen_ver="${naisen_file#naisen_}"; \
    naisen_ver="${naisen_ver%%_*}"; \
    curl -fsSL -o "${naisen_file}" \
      "https://github.com/perorin0418/naisen/releases/download/v${naisen_ver}/${naisen_file}"; \
    printf '%s\n' "${line}" | sha256sum -c -; \
    tar -xzf "${naisen_file}"; \
    install -m 0755 "${naisen_file%.tar.gz}/naisen" /usr/local/bin/naisen; \
    cd /; \
    rm -rf /tmp/naisen; \
    naisen version

# dohyo（重い処理のメモリ・CPU・I/O に上限をかけて実行するコマンド。https://github.com/perorin0418/dohyo）
# 例: dohyo ./gradlew test / dohyo -m 4g npm ci
# ビルドのたびに最新版を取ってくる（新しい版に入れ替えるときは koya build --no-cache mycc）。
# 同じリリースの SHA256SUMS と照合してから入れる。
# cgroup の準備（dohyo --setup。root と SYS_ADMIN が要る）はしないので、見張る方式で動く。
RUN set -eu; \
    case "$(uname -m)" in \
      x86_64)  dohyo_file=dohyo-linux-amd64 ;; \
      aarch64) dohyo_file=dohyo-linux-arm64 ;; \
      *) echo "unsupported arch: $(uname -m)" >&2; exit 1 ;; \
    esac; \
    mkdir /tmp/dohyo; \
    base=https://github.com/perorin0418/dohyo/releases/latest/download; \
    curl -fsSL -o "/tmp/dohyo/${dohyo_file}" "${base}/${dohyo_file}"; \
    curl -fsSL -o /tmp/dohyo/SHA256SUMS "${base}/SHA256SUMS"; \
    (cd /tmp/dohyo && grep "  ${dohyo_file}\$" SHA256SUMS | sha256sum -c -); \
    install -m 0755 "/tmp/dohyo/${dohyo_file}" /usr/local/bin/dohyo; \
    rm -rf /tmp/dohyo; \
    dohyo --version

# 入れる extras。重い ML 系（[all] に含まれる torch など）は既定では入れない。
ARG HEADROOM_EXTRAS=proxy,code
ARG HEADROOM_PYTHON=3.13

COPY --from=ghcr.io/astral-sh/uv:latest /uv /uvx /usr/local/bin/

# $HOME の下には置けない（永続ホームで隠れる）ので、Python 本体とツールを /opt に入れ、
# コマンドだけ /usr/local/bin に置く。
ENV UV_PYTHON_INSTALL_DIR=/opt/uv/python \
    UV_TOOL_DIR=/opt/uv/tools \
    UV_TOOL_BIN_DIR=/usr/local/bin
RUN uv tool install --python "${HEADROOM_PYTHON}" "headroom-ai[${HEADROOM_EXTRAS}]" \
 && uv cache clean \
 && headroom --help >/dev/null

# 更新はイメージの作り直し（koya build mycc）で行う。
# 隔離環境なので外への送信（テレメトリ・更新確認）は止める。
ENV HEADROOM_UPDATE_CHECK=off \
    HEADROOM_TELEMETRY=off \
    HEADROOM_BEACON=off

# wrap が立てたプロキシは、生きている wrap クライアントがいない状態が既定 900 秒続くと自分で終了する。
# 永続ホームを共有する別コンテナの headroom が、PID 名前空間の違いでこちらのクライアントマーカー
# （~/.headroom/clients/<port>/<PID>.json）を死んだものとして消すため、使用中でも放置すると止まる。
# 猶予を 1 年にして事実上止まらないようにする（残ったプロキシはこのコンテナの中だけで済む）。
ENV HEADROOM_WRAP_ORPHAN_GRACE_SECONDS=31536000

# 永続ホームとセッション（--session）を既定で使う（claude プロファイルと同じ）
LABEL koya.home="true" \
      koya.session="true"

# ---- ここから banto で足したもの（mycc には無い） ----
# 作業種別を banto-worker にまとめたときに、専用のプロファイル（banto-meeting-docs・banto-one-off）で足していたもの。
# PowerShell 7（Windows 向けのスクリプトをコンテナの中で試すため）
RUN dnf install -y https://github.com/PowerShell/PowerShell/releases/download/v7.4.6/powershell-7.4.6-1.rh.x86_64.rpm && dnf clean all
# 資料の読み書き・変換の道具
RUN dnf install -y git zip unzip jq yq diffutils poppler-utils file pandoc && dnf clean all
RUN pip3 install --no-cache-dir openpyxl python-docx pypdf pandas pyyaml boto3 python-dateutil tqdm requests oracledb

LABEL banto.profile="banto-worker"
