#!/bin/sh
# Installs colla on the department's Linux computer. Run it again to upgrade: earlier choices are kept,
# except for the options you give this time.
# 在部門電腦上安裝 colla。升級時再執行一次，之前的設定都會保留，這次有寫的選項才會換掉。
#
#   sudo ./deploy/install.sh --dept Firmware --admin louis,amy [options]
#
#   --admin NAMES      administrators, separated by commas  管理員，用逗號分開，建議至少兩位
#   --web ADDRESS      where the web page listens (default 0.0.0.0:8443)  網頁的位址
#   --no-web           no web page  不開網頁
#   --wall             /wall for an office screen, without login  辦公室螢幕用的頁面，不用登入
#   --usage-key FILE   read-only Cursor Admin API key, to show usage  顯示 Cursor 用量
#   --lang zh-TW|en    language for people who have not picked one  還沒選過語言的人用哪一種
set -eu

here=$(cd "$(dirname "$0")" && pwd)
dept='' admin='' web=0.0.0.0:8443 wall='' key='' lang='' usage='' more='' named='' again='' first=yes
case ${COLLA_LANG:-${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}} in
  zh* | C | C.* | POSIX | '') tongue=zh ;;
  *) tongue=en ;;
esac
# say 中文 English
say() { if [ "$tongue" = zh ]; then echo "$1"; else echo "$2"; fi; }
stop() { say "$1" "$2" >&2; exit "${3:-1}"; }

# 上次安裝時的選項，寫在 hub.env。認不得的是管理員自己加的，原樣留著
remember() {
  web=''
  while [ $# -gt 0 ]; do
    case $1 in --*=*) both=$1; shift; set -- "${both%%=*}" "${both#*=}" "$@" ;; esac
    case $1 in
      --dept) dept=$2; shift ;;
      --admin) admin=${admin:+$admin,}$2; shift ;;
      --web) web=$2; shift ;;
      --wall) wall=yes ;;
      --usage-user) usage=$(echo "$2" | sed 's/^crew-/colla-/'); shift ;;
      *) more="$more $1" ;;
    esac
    shift
  done
}
for env in /etc/colla/hub.env /etc/crew/hub.env; do
  [ -r "$env" ] || continue
  again=$(basename "$(dirname "$env")")
  # shellcheck disable=SC2046
  remember $(sed -n 's/^\(COLLA\|CREW\)_HUB_ARGS=//p' "$env" | tail -1 | tr -d '"')
  break
done

while [ $# -gt 0 ]; do
  case $1 in
    --dept) dept=$2; shift ;;
    --admin) named=${named:+$named,}$2; shift ;;
    --web) web=$2; shift ;;
    --no-web) web='' ;;
    --wall) wall=yes ;;
    --usage-key) key=$2; shift ;;
    --lang)
      lang=$2; shift
      case $lang in
        zh-TW) tongue=zh ;;
        en) tongue=en ;;
        *) stop "--lang 只能是 zh-TW 或 en" "--lang must be zh-TW or en" 2 ;;
      esac ;;
    *) stop "不認得的參數：$1" "Unknown option: $1" 2 ;;
  esac
  shift
done
[ "$(id -u)" = 0 ] || stop "請用 sudo 執行" "Please run this with sudo"
admin=${named:-$admin}
[ -n "$admin" ] ||
  stop "請用 --admin 指定管理員的 Linux 帳號，例如 --admin louis,amy" \
    "Use --admin to name the administrators' Linux accounts, for example --admin louis,amy" 2
for a in $(echo "$admin" | tr ',' ' '); do
  id "$a" >/dev/null 2>&1 || stop "這台電腦沒有 $a 這個帳號" "There is no account $a on this computer"
done
[ -n "$dept" ] || dept=$(say 部門 Department)
case $dept in *[[:space:]]*) stop "部門名稱不能有空白" "The department name cannot contain spaces" 2 ;; esac

bin=$here/../colla
[ -f "$bin" ] || bin=$here/../target/release/colla
[ -f "$bin" ] || stop "找不到 colla 執行檔" "The colla program is missing"

# colla 原本叫 crew。裝過的話，把帳號、設定和資料換成新名字。每一步都先檢查，中斷了可以再執行一次
if id crew-hub >/dev/null 2>&1 || [ -e /etc/crew/config.toml ]; then
  if [ -d /run/systemd/system ]; then
    systemctl disable --now crew-usage.service crew-hub.service >/dev/null 2>&1 || true
    rm -f /etc/systemd/system/crew-hub.service /etc/systemd/system/crew-usage.service
    systemctl daemon-reload
  fi
  ! pgrep -u crew-hub >/dev/null 2>&1 ||
    stop "crew hub 還在執行，先停止它再安裝" "crew hub is still running. Stop it first, then install"
  # 群組要先改，帳號才會跟著
  for g in crew crew-usage; do
    new=colla${g#crew}
    ! getent group "$g" >/dev/null || getent group "$new" >/dev/null || groupmod --new-name "$new" "$g"
  done
  for u in crew-hub crew-usage; do
    new=colla${u#crew}
    ! id "$u" >/dev/null 2>&1 || id "$new" >/dev/null 2>&1 || usermod --login "$new" "$u"
  done
  ! id colla-hub >/dev/null 2>&1 || usermod --home /var/lib/colla colla-hub
  for d in /etc /var/lib; do
    [ ! -d $d/crew ] || [ -e $d/colla ] || mv $d/crew $d/colla
  done
  # 換掉跟著名字走的預設值，以及說明裡的指令
  for f in /etc/colla/*.env /etc/colla/config.toml; do
    [ ! -f "$f" ] || sed -i 's/^CREW_/COLLA_/; s|/run/crew/|/run/colla/|g; s|/var/lib/crew|/var/lib/colla|g
      s/crew-usage/colla-usage/g; s|localhost/crew-box|localhost/colla-box|g; :a; s/\(#.*\)\bcrew\b/\1colla/; ta' "$f"
  done
  rm -f /usr/local/bin/crew
  say "原本的 crew 已經換成 colla，成員、設定和訊息都還在" \
    "The existing crew installation is now colla. Members, settings and messages are still there"
fi

nologin=$(command -v nologin || echo /bin/false)
getent group colla >/dev/null || groupadd --system colla
id colla-hub >/dev/null 2>&1 ||
  useradd --system --gid colla --home-dir /var/lib/colla --no-create-home --shell "$nologin" colla-hub

# 只是改選項的話，不必請大家重新打開
! cmp -s "$bin" /usr/local/bin/colla || again=''; [ ! -e /usr/local/bin/colla ] || first=''
install -m 0755 "$bin" /usr/local/bin/colla
install -d -m 0755 /etc/colla /srv/skills /srv/tools
# 每個人只能刪除自己建立的資料夾，其他群組的人進不來
install -d -o root -g colla -m 1770 /srv/jobs
if [ -e /etc/colla/config.toml ]; then
  [ -z "$lang" ] || say "/etc/colla/config.toml 沒有更動。要指定語言的話，在裡面的 [ui] 加上 lang = \"$lang\"" \
    "/etc/colla/config.toml was not changed. To set the language, add lang = \"$lang\" under [ui] in that file"
else
  example=$here/config.example.toml
  [ "$tongue" = zh ] || example=$here/config.example.en.toml
  install -m 0644 "$example" /etc/colla/config.toml
  [ -z "$lang" ] || sed -i "s/^# lang = \"[^\"]*\" */lang = \"$lang\"                  /" /etc/colla/config.toml
fi

if [ -n "$key" ]; then
  id colla-usage >/dev/null 2>&1 ||
    useradd --system --user-group --home-dir / --no-create-home --shell "$nologin" colla-usage
  install -o colla-usage -g colla-usage -m 0400 "$key" /etc/colla/cursor-admin.key
  usage=colla-usage
fi
args="--dept $dept --admin $admin"
[ -z "$web" ] || args="$args --web $web"
[ -z "$wall" ] || args="$args --wall"
[ -z "$usage" ] || args="$args --usage-user $usage"
args=$args$more
# 只換掉這一行，管理員加的其他行都留著
touch /etc/colla/hub.env
{ grep -v '^COLLA_HUB_ARGS=' /etc/colla/hub.env || true; printf 'COLLA_HUB_ARGS=%s\n' "$args"; } >/etc/colla/hub.env.new
mv /etc/colla/hub.env.new /etc/colla/hub.env

if [ -d /run/systemd/system ]; then
  install -m 0644 "$here/colla-hub.service" /etc/systemd/system/
  [ -z "$usage" ] || install -m 0644 "$here/colla-usage.service" /etc/systemd/system/
  systemctl daemon-reload
  systemctl enable colla-hub.service
  systemctl restart colla-hub.service
  [ -z "$usage" ] || { systemctl enable colla-usage.service; systemctl restart colla-usage.service; }
else
  say "這台電腦沒有使用 systemd。請自行以 colla-hub 帳號、colla 群組執行：colla hub $args" \
    "This computer does not use systemd. Start this yourself as the user colla-hub, group colla: colla hub $args"
fi

for c in podman git setfacl; do
  command -v "$c" >/dev/null || say "還需要安裝：$c" "Still to be installed: $c"
done
say "
安裝完成。部門：$dept　管理員：$admin　網頁：${web:-沒有開}
要更改的話，再執行一次 install.sh，只寫要換掉的選項就好。" "
Installed. Department: $dept   Administrators: $admin   Web page: ${web:-off}
To change any of these, run install.sh again with just the options you want to replace."

if [ -n "$again" ]; then
  say "
這次是升級。每個人執行一次 colla stop 再打開 colla，就會換成新版。
正在執行的 agent 會先結束，打開後可以接續對話。" "
This was an upgrade. Everyone runs colla stop once and opens colla again to switch to the new version.
Running agents end first, their conversations can be continued afterwards."
  [ "$again" != crew ] || say "要替同事執行工作的人，還要重新執行 colla setup 與 colla check。" \
    "Everyone who runs jobs for coworkers also needs to run colla setup and colla check again."
elif [ -n "$first" ]; then
  say "
接下來：
  1. 把成員加入群組，之後要重新登入：usermod -aG colla 帳號
  2. 確認每位成員在 /etc/subuid 與 /etc/subgid 都有一行。沒有的話：
     usermod --add-subuids 100000-165535 --add-subgids 100000-165535 帳號（每個人的範圍不能重疊）
  3. 登記誰能用哪些 repo：colla admin repo uart-fw amy ben（由管理員執行）
  4. 要替同事執行工作的人，各自執行 colla setup 與 colla check" "
What is left to do:
  1. Add each member to the group, they need to log in again afterwards: usermod -aG colla ACCOUNT
  2. Make sure every member has a line in /etc/subuid and /etc/subgid. If not:
     usermod --add-subuids 100000-165535 --add-subgids 100000-165535 ACCOUNT (ranges must not overlap)
  3. Say who may use which repo: colla admin repo uart-fw amy ben (as an administrator)
  4. Everyone who wants to run jobs for coworkers: colla setup, then colla check"
fi
