#!/bin/bash

if type update-alternatives >/dev/null 2>&1; then
    # Remove previous link if it doesn't use update-alternatives
    if [ -L '/usr/bin/${executable}' -a -e '/usr/bin/${executable}' -a "`readlink '/usr/bin/${executable}'`" != '/etc/alternatives/${executable}' ]; then
        rm -f '/usr/bin/${executable}'
    fi
    update-alternatives --install '/usr/bin/${executable}' '${executable}' '/opt/${sanitizedProductName}/${executable}' 100 || ln -sf '/opt/${sanitizedProductName}/${executable}' '/usr/bin/${executable}'
else
    ln -sf '/opt/${sanitizedProductName}/${executable}' '/usr/bin/${executable}'
fi

# Phone sign-in's privileged helper checks that these package directories are root-controlled.
MESH_DROP_INSTALL_DIR='/opt/${sanitizedProductName}'
if [ -d "$MESH_DROP_INSTALL_DIR" ] && [ ! -L "$MESH_DROP_INSTALL_DIR" ] &&
   [ -d "$MESH_DROP_INSTALL_DIR/resources" ] && [ ! -L "$MESH_DROP_INSTALL_DIR/resources" ] &&
   [ -d "$MESH_DROP_INSTALL_DIR/resources/phone-login" ]; then
    chmod go-w -- "$MESH_DROP_INSTALL_DIR" "$MESH_DROP_INSTALL_DIR/resources"
    PHONE_LOGIN_UNIT="$MESH_DROP_INSTALL_DIR/resources/phone-login/meshdrop-phone-login.service"
    if [ ! -L "$MESH_DROP_INSTALL_DIR/resources/phone-login" ] &&
       [ -f "$PHONE_LOGIN_UNIT" ] && [ ! -L "$PHONE_LOGIN_UNIT" ]; then
        chmod go-w -- "$PHONE_LOGIN_UNIT"
    fi
fi

# An opted-in installation keeps using the new broker after an upgrade.
if [ -x "$MESH_DROP_INSTALL_DIR/resources/phone-login/meshdrop-phone-login" ] &&
   command -v systemctl >/dev/null 2>&1 &&
   systemctl is-active --quiet meshdrop-phone-login.service; then
    systemctl try-restart meshdrop-phone-login.service || true
fi

# Check if user namespaces are supported by the kernel and working with a quick test:
if ! { [[ -L /proc/self/ns/user ]] && unshare --user true; }; then
    # Use SUID chrome-sandbox only on systems without user namespaces:
    chmod 4755 '/opt/${sanitizedProductName}/chrome-sandbox' || true
else
    chmod 0755 '/opt/${sanitizedProductName}/chrome-sandbox' || true
fi

if hash update-mime-database 2>/dev/null; then
    update-mime-database /usr/share/mime || true
fi

if hash update-desktop-database 2>/dev/null; then
    update-desktop-database /usr/share/applications || true
fi

# Install apparmor profile. (Ubuntu 24+)
# First check if the version of AppArmor running on the device supports our profile.
# This is in order to keep backwards compatibility with Ubuntu 22.04 which does not support abi/4.0.
# In that case, we just skip installing the profile since the app runs fine without it on 22.04.
#
# Those apparmor_parser flags are akin to performing a dry run of loading a profile.
# https://wiki.debian.org/AppArmor/HowToUse#Dumping_profiles
#
# Unfortunately, at the moment AppArmor doesn't have a good story for backwards compatibility.
# https://askubuntu.com/questions/1517272/writing-a-backwards-compatible-apparmor-profile
if apparmor_status --enabled > /dev/null 2>&1; then
  APPARMOR_PROFILE_SOURCE='/opt/${sanitizedProductName}/resources/apparmor-profile'
  APPARMOR_PROFILE_TARGET='/etc/apparmor.d/${executable}'
  if apparmor_parser --skip-kernel-load --debug "$APPARMOR_PROFILE_SOURCE" > /dev/null 2>&1; then
    cp -f "$APPARMOR_PROFILE_SOURCE" "$APPARMOR_PROFILE_TARGET"

    # Updating the current AppArmor profile is not possible and probably not meaningful in a chroot'ed environment.
    # Use cases are for example environments where images for clients are maintained.
    # There, AppArmor might correctly be installed, but live updating makes no sense.
    if ! { [ -x '/usr/bin/ischroot' ] && /usr/bin/ischroot; } && hash apparmor_parser 2>/dev/null; then
      # Extra flags taken from dh_apparmor:
      # > By using '-W -T' we ensure that any abstraction updates are also pulled in.
      # https://wiki.debian.org/AppArmor/Contribute/FirstTimeProfileImport
      apparmor_parser --replace --write-cache --skip-read-cache "$APPARMOR_PROFILE_TARGET"
    fi
  else
    echo "Skipping the installation of the AppArmor profile as this version of AppArmor does not seem to support the bundled profile"
  fi
fi

# The meshdrop command line (resources/meshdrop runs the Rust binary resources/core/meshdrop).
ln -sf '/opt/${sanitizedProductName}/resources/meshdrop' '/usr/bin/meshdrop'
chmod 0755 '/opt/${sanitizedProductName}/resources/meshdrop' || true

# A V4L2 camera for the phone (v4l2loopback ships with Ubuntu's kernel): Chrome, Zoom and other apps that only list
# V4L2 cameras find it as "MeshDrop camera" while a phone streams. An existing v4l2loopback setup (OBS) stays as it is.
if modinfo v4l2loopback >/dev/null 2>&1; then
    if [ -f /etc/modprobe.d/meshdrop-camera.conf ] || ! grep -rqs '^options v4l2loopback' /etc/modprobe.d; then
        echo 'options v4l2loopback devices=1 exclusive_caps=1 card_label="MeshDrop camera"' > /etc/modprobe.d/meshdrop-camera.conf
        echo v4l2loopback > /etc/modules-load.d/meshdrop-camera.conf
        if ! { [ -x '/usr/bin/ischroot' ] && /usr/bin/ischroot; } && ! grep -qs '^v4l2loopback ' /proc/modules; then
            modprobe v4l2loopback || true
        fi
    fi
fi
