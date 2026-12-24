# Privacy

Reefora Drop is made by Md. Hafijur Rahman. It has no server for your files or messages. A small
counter only counts how many devices use the app.

- **Transfers go device to device.** Files, folders, text and the clipboard travel directly between
  your paired devices over your local network, or through a hub running on your own PC. They are
  end-to-end encrypted. Nothing is sent to the developer or to any third-party cloud.
- **No accounts, no ads, no tracking.** Reefora Drop does not collect crash reports or what you do in the
  app, and has no sign-in.
- **Counting devices.** Once a day the app sends the developer's counter its version, the system (such as
  "linux" or "android") and a code, so that a device counts once. The code is a hash made from a number of
  your device. It changes every month, so two months cannot be linked, and the number itself never leaves
  your device. The codes of a month are deleted once it is over; only the totals stay. The counter runs on
  Cloudflare, which sees your network address while it answers; the counter does not store it. To turn
  this off: Settings › General › **Count this device**. A new device waits a day before it sends anything.
- **Asking for Full Drive access.** Only if you ask for it: the app sends the developer the address of your
  Google account and the message you type, so that they can accept or decline. Both are stored on Cloudflare
  with the date and the answer. A declined request is deleted after 90 days; an accepted one stays until the
  developer deletes it. Your Google sign-in and your files go only between your device and Google.
- **Pairing comes first.** Remote input (touchpad, keyboard, media keys), notification mirroring, the
  camera, microphone and sound streams, and folder sync work only between devices you have paired,
  and only after you allow them on the device being controlled or read.
- **No Wi-Fi mode** uses Bluetooth and Wi-Fi hotspots only to reach your own devices. On a phone,
  Android asks for the nearby-devices permission (location on Android 12 and older) to start or join
  a hotspot; Reefora Drop does not use or store your location. A hotspot's name and password go only to
  your paired devices.
- **Guests** (the QR link) can send or receive only what you accept in the moment.
- **Optional internet access** uses services you choose and set up yourself (for example your own
  Tailscale or Cloudflare account, or a port-forward). Those services have their own privacy
  policies; Reefora Drop sends them nothing beyond what that connection needs.
- **Your data stays on your devices:** the inbox, settings and keys live in the app's own folder on
  each device (the config folder on the PC) and are removed when you uninstall and delete that folder.

Questions: open an issue at https://github.com/Hafij-DEU/MeshDrop/issues
