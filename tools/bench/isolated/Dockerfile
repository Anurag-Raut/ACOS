FROM archlinux:base
RUN pacman -Syu --noconfirm --needed \
        python bubblewrap iproute2 procps-ng util-linux coreutils bash git python-yaml \
        alsa-lib at-spi2-core ca-certificates cairo cups dbus expat fontconfig freetype2 \
        glib2 libdrm libffi libx11 libxau libxcb libxcomposite libxdamage libxdmcp \
        libxext libxfixes libxi libxkbcommon libxrandr libxrender libxshmfence \
        mesa nspr nss pango pcre2 systemd-libs ttf-liberation util-linux-libs zlib \
    && pacman -Scc --noconfirm
