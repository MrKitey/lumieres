# Lumières

A small desktop app (Rust + egui) to control **WiZ** smart bulbs on your local network.

- Automatic discovery of WiZ bulbs (UDP broadcast).
- On / off, brightness and color, for one bulb or all of them at once.
- WiZ modes: **Color** (RGB, plus warm and cool white), **White** (2200–6500 K) and 32 **scenes** with adjustable speed.
- **Ambient mode**: bulbs take the dominant color of your screen, with a global keyboard shortcut to turn it on or off.
- **Ambient history**: the last 10 applied ambients (all their colors); click one to apply it again.

[![1](images/1.png)](images/1.png)

## Requirements

- Rust (2024 edition): `sudo pacman -S rust` or [rustup](https://rustup.rs).
- The bulbs and the computer on the **same local network**.
- Linux build dependencies (for the `pipewire` crate): `pipewire`, `clang`, `pkg-config`.
- For ambient mode and the global shortcut (Linux): a running `xdg-desktop-portal` with a backend that
  provides **ScreenCast** and **GlobalShortcuts**, e.g. `xdg-desktop-portal-kde` on KDE Plasma.

  On Arch: `sudo pacman -S pipewire clang pkgconf xdg-desktop-portal-kde`

## Build and run

```sh
cargo run --release
```

Install (binary in `~/.cargo/bin`, which must be in your `PATH`):

```sh
cargo install --path .
cp local.lights.Lights.desktop ~/.local/share/applications/
```

The `.desktop` file is **required for the global shortcut**: the desktop identifies the app through it (its name must stay `local.lights.Lights.desktop`).

## Firewall (important for WiZ bulbs)

WiZ bulbs are discovered by sending a UDP **broadcast** request (port `38899`). Each bulb replies from its own IP address. The kernel's connection tracking does not match that reply with the request sent to `255.255.255.255`, so the firewall treats it as an unsolicited incoming packet and **drops it**.

Result: **no WiZ bulb found**, even though the bulbs work.

You need to allow incoming UDP packets coming **from source port 38899** and from your local network.

### 1. Find your local network

```sh
ip -4 route | grep -v default
```

Example output: `192.168.1.0/24 dev enp10s0 ...`. In this example the network is **`192.168.1.0/24`**. Replace this value in all the commands below.

### 2. Find which firewall is active

```sh
systemctl is-active ufw firewalld nftables iptables
```

Then apply **only one** of the following sections: the one for the firewall marked `active`.

### ufw

```sh
sudo ufw allow proto udp from 192.168.1.0/24 port 38899
```

`port` right after `from` means the **source port**, which is what we want here.

- Check: `sudo ufw status numbered`
- Undo: `sudo ufw delete allow proto udp from 192.168.1.0/24 port 38899`

### firewalld

```sh
sudo firewall-cmd --permanent --add-rich-rule='rule family="ipv4" source address="192.168.1.0/24" source-port port="38899" protocol="udp" accept'
sudo firewall-cmd --reload
```

- Check: `sudo firewall-cmd --list-rich-rules`
- Undo: the same command with `--remove-rich-rule` instead of `--add-rich-rule`, then `--reload`.

### nftables (manual configuration)

First display the name of your table and input chain:

```sh
sudo nft list ruleset | grep -E 'table|chain'
```

With the default Arch configuration (`table inet filter`, `chain input`):

```sh
sudo nft insert rule inet filter input ip saddr 192.168.1.0/24 udp sport 38899 accept
```

This rule is lost on reboot. To make it permanent, add the following line to the `input` chain in `/etc/nftables.conf`:

```
ip saddr 192.168.1.0/24 udp sport 38899 accept
```

### iptables

```sh
sudo iptables -I INPUT -s 192.168.1.0/24 -p udp --sport 38899 -j ACCEPT
```

- Make permanent (Arch): `sudo iptables-save | sudo tee /etc/iptables/iptables.rules`
- Undo: the same command with `-D` instead of `-I`.

### Windows

In an **administrator** PowerShell:

```powershell
netsh advfirewall firewall add rule name="Lights WiZ" dir=in action=allow protocol=UDP remoteport=38899 remoteip=localsubnet
```

Undo: `netsh advfirewall firewall delete rule name="Lights WiZ"`

### Test without the app

Query a bulb directly (IP address shown in your router or with `ip neigh`):

```sh
echo -n '{"method":"getPilot","params":{}}' | nc -u -w1 192.168.1.10 38899
```

If the bulb replies **here** but the app does not find it, it's the firewall.

## Bulb setup

### WiZ

In the WiZ mobile app: **Settings → Security → "Allow local communication"** must be **enabled**.

Without this option the bulb answers state requests but rejects every command. The app then shows `Invalid params (local communication disabled in the WiZ app?)` in the status bar.

## Ambient mode

1. Run a search: the **Ambient** switch stays disabled until a bulb is found.
2. Pick the capture **interval** (5 to 600 s, 60 s by default).
3. Turn **Ambient** on.
4. The first time, the desktop shows a dialog to **choose the screen** to capture. The choice is remembered
   (restore token in `$XDG_STATE_HOME/lights/screencast-token`, by default `~/.local/state/lights/`);
   delete that file to pick another screen. Cancelling the dialog turns ambient mode off.

At every interval, the app:

1. grabs one frame of the chosen screen through PipeWire;
2. computes the average color weighted by saturation, with boosted saturation (a grey or black screen gives white);
3. applies it to the bulbs that have **Follows ambient** checked (they switch to Color mode), unless it barely changed (less than 5 % per channel).

The last capture and the resulting color are shown in the app, so you can check what was seen (time in UTC). The capture is downscaled in memory and never written to disk.

The mode is always **off at launch**. The interval and ambient history are remembered.

### Global shortcut

- On first launch, the desktop asks you to confirm the shortcut (suggested: **Ctrl+Alt+L**).
- The shortcut toggles ambient mode, even when the app does not have focus.
- To change it on KDE: the **Edit…** button in the app, or **System Settings → Keyboard → Shortcuts → Lights**. On other desktops, use their shortcut settings.

If the status bar shows `Global shortcut unavailable`, check that your portal backend supports GlobalShortcuts and that the `.desktop` file is installed (see *Build and run*).

## Known limitations

- Ambient mode and the global shortcut are **Linux only** (XDG portals). On Windows the app works but capture returns an error.
- The **Edit…** shortcut button opens KDE System Settings only.
- WiZ discovery: a single broadcast on the default network interface.

## Tests

```sh
cargo test
```

## License

MIT
