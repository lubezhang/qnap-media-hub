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

is_running() {
  if [ -f "$PID_FILE" ]; then
    PID=$(/bin/cat "$PID_FILE" 2>/dev/null)
    if [ -n "$PID" ] && [ -d "/proc/$PID" ]; then
      if /bin/grep -q "$BIN_NAME" "/proc/$PID/comm" 2>/dev/null; then
        return 0
      fi
      if tr '\0' ' ' < "/proc/$PID/cmdline" 2>/dev/null | /bin/grep -q "$BIN_NAME"; then
        return 0
      fi
    fi
  fi
  return 1
}

rotate_log_if_large() {
  if [ -f "$BOOT_LOG" ]; then
    SIZE=$(wc -c < "$BOOT_LOG" 2>/dev/null | tr -dc '0-9')
    # Rotate when bootstrap.log exceeds 10MB
    if [ -n "$SIZE" ] && [ "$SIZE" -gt 10485760 ]; then
      /bin/mv -f "$BOOT_LOG" "${BOOT_LOG}.1" 2>/dev/null || true
    fi
  fi
}

mount_optional_data_share() {
  # Auto bind-mount when user creates /share/QnapMediaHubData for convenient backups/logs
  if [ -e "/share/QnapMediaHubData" ] && [ ! -e "${DATA_DIR}/.disableDataBind" ]; then
    LINK_TARGET=$(readlink /share/QnapMediaHubData 2>/dev/null || true)
    REAL_SHARE="${LINK_TARGET:+/share/${LINK_TARGET}}"
    if [ -n "$REAL_SHARE" ] && [ -d "$REAL_SHARE" ]; then
      if /bin/mount | /bin/grep -q "/share/QnapMediaHubData/data"; then
        /bin/umount -f "/share/QnapMediaHubData/data" 2>/dev/null || true
      fi
      /bin/mkdir -p "/share/QnapMediaHubData/data"
      /bin/mount --bind "$DATA_DIR" "/share/QnapMediaHubData/data" 2>/dev/null || \
        log_err "Failed to bind-mount QnapMediaHubData"
    fi
  fi
}

unmount_optional_data_share() {
  if /bin/mount | /bin/grep -q "/share/QnapMediaHubData/data"; then
    /bin/umount -f "/share/QnapMediaHubData/data" 2>/dev/null || true
  fi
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
    rotate_log_if_large
    mount_optional_data_share

    export LC_ALL="en_US.UTF-8"
    export LANG="en_US.UTF-8"
    export LANGUAGE="en_US.UTF-8"
    export TMPDIR="$TMP_DIR"
    export PATH="${QPKG_DIR}/bin:${PATH}"
    export RUST_LOG="${RUST_LOG:-info}"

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
    if is_running; then
      PID=$(/bin/cat "$PID_FILE")
      log_info "Stopping QnapMediaHub (PID $PID)..."
      kill -15 "$PID" 2>/dev/null || true
      COUNT=15
      while [ "$COUNT" -gt 0 ] && [ -d "/proc/$PID" ]; do
        /bin/sleep 1
        COUNT=$((COUNT - 1))
      done
      if [ -d "/proc/$PID" ]; then
        log_info "Graceful stop timed out; sending SIGKILL to $PID"
        kill -9 "$PID" 2>/dev/null || true
        /bin/sleep 1
      fi
    fi

    STRAY_PIDS=$(ps -ef 2>/dev/null | grep "${QPKG_DIR}/${BIN_NAME}" | grep -v grep | awk '{print $1}' || true)
    if [ -n "$STRAY_PIDS" ]; then
      kill -9 $STRAY_PIDS 2>/dev/null || true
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
