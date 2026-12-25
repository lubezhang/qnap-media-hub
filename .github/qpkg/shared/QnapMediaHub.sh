#!/bin/sh
#########################################################################
# QnapMediaHub init-script (QTS / QuTS hero BusyBox POSIX sh)
#########################################################################

CONF=/etc/config/qpkg.conf
QPKG_NAME="QnapMediaHub"
QPKG_DIR=$(/sbin/getcfg -f "$CONF" "$QPKG_NAME" Install_Path)
BIN_NAME="qnap-media-hub"
DATA_DIR="${QPKG_DIR}/data"
LOG_DIR="${DATA_DIR}/logs"
TMP_DIR="${DATA_DIR}/tmp"
PID_FILE="${DATA_DIR}/qnap-media-hub.pid"
BOOT_LOG="${LOG_DIR}/bootstrap.log"

log_info() {
  echo "[QnapMediaHub] $1"
  /sbin/log_tool -t 0 -a "[QnapMediaHub] $1" 2>/dev/null || true
}

log_err() {
  echo "[QnapMediaHub] ERROR: $1"
  /sbin/log_tool -t 2 -a "[QnapMediaHub] $1" 2>/dev/null || true
}

pid_matches_app() {
  _pid="$1"
  [ -n "$_pid" ] && [ -d "/proc/$_pid" ] || return 1
  if /bin/grep -q "$BIN_NAME" "/proc/$_pid/comm" 2>/dev/null; then
    return 0
  fi
  if tr '\0' ' ' < "/proc/$_pid/cmdline" 2>/dev/null | /bin/grep -qF "$BIN_NAME"; then
    return 0
  fi
  return 1
}

is_running() {
  if [ -f "$PID_FILE" ]; then
    PID=$(/bin/cat "$PID_FILE" 2>/dev/null)
    if pid_matches_app "$PID"; then
      return 0
    fi
  fi
  return 1
}

resolve_real_dir() {
  _p="$1"
  [ -d "$_p" ] || return 1
  (cd "$_p" 2>/dev/null && pwd -P)
}

is_mount_active() {
  _target="$1"
  [ -n "$_target" ] || return 1
  [ -r /proc/mounts ] || return 1
  awk -v t="$_target" '$2 == t { found=1 } END { exit !found }' /proc/mounts 2>/dev/null
}

mount_optional_data_share() {
  # Auto bind-mount when user creates /share/QnapMediaHubData for convenient backups/logs
  if [ -e "/share/QnapMediaHubData" ] && [ ! -e "${DATA_DIR}/.disableDataBind" ]; then
    REAL_SHARE="$(resolve_real_dir "/share/QnapMediaHubData" || true)"
    if [ -n "$REAL_SHARE" ] && [ -d "$REAL_SHARE" ]; then
      MOUNT_POINT="${REAL_SHARE}/data"
      if is_mount_active "$MOUNT_POINT"; then
        /bin/umount -f "$MOUNT_POINT" 2>/dev/null || true
      fi
      if is_mount_active "/share/QnapMediaHubData/data"; then
        /bin/umount -f "/share/QnapMediaHubData/data" 2>/dev/null || true
      fi
      /bin/mkdir -p "$MOUNT_POINT"
      /bin/mount --bind "$DATA_DIR" "$MOUNT_POINT" 2>/dev/null || \
        log_err "Failed to bind-mount QnapMediaHubData"
    fi
  fi
}

unmount_optional_data_share() {
  REAL_SHARE="$(resolve_real_dir "/share/QnapMediaHubData" || true)"
  if [ -n "$REAL_SHARE" ] && is_mount_active "${REAL_SHARE}/data"; then
    /bin/umount -f "${REAL_SHARE}/data" 2>/dev/null || true
  fi
  if is_mount_active "/share/QnapMediaHubData/data"; then
    /bin/umount -f "/share/QnapMediaHubData/data" 2>/dev/null || true
  fi
}

find_stray_pids() {
  _app_bin="${QPKG_DIR}/${BIN_NAME}"
  [ -n "$QPKG_DIR" ] || return 0
  for _proc in /proc/[0-9]*; do
    _p="${_proc##*/}"
    [ -r "${_proc}/cmdline" ] || continue
    _cmd="$(tr '\0' ' ' < "${_proc}/cmdline" 2>/dev/null || true)"
    case "$_cmd" in
      *"$_app_bin"*) echo "$_p" ;;
    esac
  done
}

case "$1" in
  start)
    ENABLED=$(/sbin/getcfg "$QPKG_NAME" Enable -u -d FALSE -f "$CONF")
    if [ "$ENABLED" != "TRUE" ]; then
      echo "$QPKG_NAME is disabled."
      exit 1
    fi

    if [ -z "$QPKG_DIR" ] || [ ! -d "$QPKG_DIR" ]; then
      log_err "Install_Path not found for $QPKG_NAME"
      exit 1
    fi

    if is_running; then
      log_info "Already running (PID $(/bin/cat "$PID_FILE"))."
      exit 0
    fi

    [ -f "$PID_FILE" ] && /bin/rm -f "$PID_FILE"

    /bin/mkdir -p "$DATA_DIR/db/backups" "$DATA_DIR/cache/images" "$LOG_DIR" "$TMP_DIR"
    LOCK_DIR="${DATA_DIR}/.start.lock"
    if ! /bin/mkdir "$LOCK_DIR" 2>/dev/null; then
      LOCK_PID=""
      [ -f "${LOCK_DIR}/pid" ] && LOCK_PID="$(tr -dc '0-9' < "${LOCK_DIR}/pid" 2>/dev/null || true)"
      LOCK_STALE=0
      if [ -n "$LOCK_PID" ] && ! kill -0 "$LOCK_PID" 2>/dev/null; then
        LOCK_STALE=1
      elif [ -z "$LOCK_PID" ] && [ -n "$(find "$LOCK_DIR" -maxdepth 0 -mmin +1 2>/dev/null || true)" ]; then
        LOCK_STALE=1
      fi
      if [ "$LOCK_STALE" = "1" ]; then
        log_info "Cleaning up stale start lock directory."
        /bin/rm -rf "$LOCK_DIR" 2>/dev/null || true
      fi
      if ! /bin/mkdir "$LOCK_DIR" 2>/dev/null; then
        log_err "Another start operation is already in progress."
        exit 1
      fi
    fi
    echo "$$" > "${LOCK_DIR}/pid" 2>/dev/null || true
    trap '/bin/rm -rf "$LOCK_DIR" 2>/dev/null || true' EXIT INT TERM
    if [ -f "$BOOT_LOG" ]; then
      SIZE=$(wc -c < "$BOOT_LOG" 2>/dev/null | tr -dc '0-9')
      if [ -n "$SIZE" ] && [ "$SIZE" -gt 10485760 ]; then
        /bin/mv -f "$BOOT_LOG" "${BOOT_LOG}.1" 2>/dev/null || true
      fi
    fi
    mount_optional_data_share

    export LC_ALL="en_US.UTF-8"
    export LANG="en_US.UTF-8"
    export LANGUAGE="en_US.UTF-8"
    export TMPDIR="$TMP_DIR"
    export PATH="${QPKG_DIR}/bin:${PATH}"
    export RUST_LOG="${RUST_LOG:-info}"
    export TOKIO_WORKER_THREADS="${TOKIO_WORKER_THREADS:-4}"
    export MALLOC_ARENA_MAX="${MALLOC_ARENA_MAX:-2}"
    export QNAP_MEDIA_HUB_DISABLE_STDOUT_LOG="1"

    if [ -x /sbin/getsysinfo ]; then
      export QNAP_MEDIA_HUB_DEVICE_MODEL="$(/sbin/getsysinfo model 2>/dev/null || true)"
    fi
    if [ -x /sbin/getcfg ]; then
      QTS_VER="$(/sbin/getcfg system version 2>/dev/null || true)"
      QTS_NUM="$(/sbin/getcfg system Number 2>/dev/null || true)"
      if [ -n "$QTS_VER" ]; then
        export QNAP_MEDIA_HUB_PLATFORM_VERSION="QTS ${QTS_VER}${QTS_NUM:+.${QTS_NUM}}"
      fi
      QPKG_INST_VER="$(/sbin/getcfg -f "$CONF" "$QPKG_NAME" Version 2>/dev/null || true)"
      if [ -n "$QPKG_INST_VER" ]; then
        export QNAP_MEDIA_HUB_QPKG_VERSION="$QPKG_INST_VER"
      fi
    fi

    ulimit -n 8192 2>/dev/null || true

    cd "$QPKG_DIR" || exit 1
    log_info "Starting QnapMediaHub..."
    (
      trap '' HUP
      exec "${QPKG_DIR}/${BIN_NAME}" --data-dir "$DATA_DIR" >> "$BOOT_LOG" 2>&1 < /dev/null
    ) &
    echo $! > "$PID_FILE"
    /bin/sleep 2
    if is_running; then
      log_info "Started successfully (PID $(/bin/cat "$PID_FILE"))."
    else
      /bin/rm -f "$PID_FILE"
      TAIL_ERR="$(tail -n 3 "$BOOT_LOG" 2>/dev/null | tr '\r\n' ' ' | cut -c 1-240)"
      if [ -n "$TAIL_ERR" ]; then
        log_err "Failed to start: $TAIL_ERR (see $BOOT_LOG)"
      else
        log_err "Failed to start (empty log). Check $BOOT_LOG"
      fi
      exit 1
    fi
    ;;

  stop)
    if [ -z "$QPKG_DIR" ]; then
      log_err "Install_Path not found for $QPKG_NAME"
      exit 1
    fi
    if is_running; then
      PID=$(/bin/cat "$PID_FILE")
      log_info "Stopping QnapMediaHub (PID $PID)..."
      kill -15 "$PID" 2>/dev/null || true
      # 对齐 qpkg.cfg QPKG_TIMEOUT="10,30"，给 SQLite WAL checkpoint 预留 25s
      COUNT=25
      while [ "$COUNT" -gt 0 ] && pid_matches_app "$PID"; do
        /bin/sleep 1
        COUNT=$((COUNT - 1))
      done
      if pid_matches_app "$PID"; then
        log_info "Graceful stop timed out; sending SIGKILL to $PID"
        kill -9 "$PID" 2>/dev/null || true
        /bin/sleep 1
      fi
    fi

    STRAY_PIDS="$(find_stray_pids)"
    if [ -n "$STRAY_PIDS" ]; then
      for _sp in $STRAY_PIDS; do
        pid_matches_app "$_sp" && kill -15 "$_sp" 2>/dev/null || true
      done
      /bin/sleep 3
      for _sp in $STRAY_PIDS; do
        pid_matches_app "$_sp" && kill -9 "$_sp" 2>/dev/null || true
      done
    fi

    unmount_optional_data_share
    /bin/rm -f "$PID_FILE"
    log_info "Stopped."
    ;;

  restart)
    "$0" stop
    /bin/sleep 2
    "$0" start
    ;;

  status)
    if is_running; then
      echo "$QPKG_NAME is running (PID $(/bin/cat "$PID_FILE"))."
      exit 0
    fi
    echo "$QPKG_NAME is stopped."
    exit 3
    ;;

  *)
    echo "Usage: $0 {start|stop|restart|status}"
    exit 1
    ;;
esac

exit 0
