#!/bin/sh
# 仅安装当前用户的程序、菜单和可选的文件管理器操作。
set -eu
cd -- "$(dirname -- "$0")"
bin="$HOME/.local/bin"
share="${XDG_DATA_HOME:-$HOME/.local/share}"
case "$HOME" in
  /*) ;;
  *) echo "无法识别用户目录" >&2; exit 1 ;;
esac
install -Dm755 Bucolic "$bin/Bucolic"
install -Dm755 bucolic-cli "$bin/bucolic-cli"
install -Dm644 bucolic.svg "$share/icons/hicolor/scalable/apps/bucolic.svg"
install -d "$share/applications" "$share/bucolic"
install -m644 LICENSE 使用说明.html 第三方许可.txt "$share/bucolic/"
cat > "$share/applications/Bucolic.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Bucolic
Comment=比较、合并和同步文件
Exec=sh -c "exec \\"\\$HOME/.local/bin/Bucolic\\" -- \\"\\$@\\"" bucolic %F
Icon=bucolic
Terminal=false
Categories=Utility;FileTools;
DESKTOP

if [ "${1:-}" = "--menus" ]; then
    for scripts in nautilus/scripts nemo/scripts; do
        install -d "$share/$scripts"
        for flag in mark-left compare-right; do
            case "$flag" in
                mark-left) label="Bucolic 选作左侧" ;;
                compare-right) label="Bucolic 与左侧比较" ;;
            esac
            action="$share/$scripts/$label"
            cat > "$action" <<EOF
#!/bin/sh
[ "\$#" -eq 1 ] || exit 1
case "\$1" in
    /*) location="\$1" ;;
    *) location="\$PWD/\$1" ;;
esac
exec "\$HOME/.local/bin/Bucolic" --$flag "\$location"
EOF
            chmod 755 "$action"
        done
    done
    install -d "$share/kio/servicemenus"
    menu="$share/kio/servicemenus/bucolic.desktop"
    cat > "$menu" <<'DESKTOP'
[Desktop Entry]
Type=Service
MimeType=all/all;inode/directory;
X-KDE-Protocol=file
X-KDE-RequiredNumberOfUrls=1
Actions=left;compare;

[Desktop Action left]
Name=Bucolic 选作左侧
Icon=bucolic
Exec=sh -c "exec \\"\\$HOME/.local/bin/Bucolic\\" --mark-left \\"\\$1\\"" bucolic %f

[Desktop Action compare]
Name=Bucolic 与左侧比较
Icon=bucolic
Exec=sh -c "exec \\"\\$HOME/.local/bin/Bucolic\\" --compare-right \\"\\$1\\"" bucolic %f
DESKTOP
    chmod 755 "$menu"
fi
echo "已将 Bucolic 安装到当前用户的应用程序菜单。"
