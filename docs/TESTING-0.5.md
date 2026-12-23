# Trying 0.5 on real machines

The automated tests cover all of this on one computer. These steps confirm it on the real thing. Your server and the computer you're using must both be on 0.5.

1. **The app.** On your desktop, install or update, then open Buddybackup from the app menu. A window opens, not a browser tab. If a browser opens instead, Home says why (usually GTK 4 or libadwaita is missing or too old).
2. **Everything KeePass.** Protect something, "All KeePass databases". Compare the list with what you have.
3. **A friend, over the internet.** Make an invite while your friend has their app open. Both windows should show each step, ending with copies on both sides.
4. **Proof.** On Home, "Check everything now". Each item should say when each friend last proved its copy.
5. **A second device.** Computers, "Add a device"; use the code on a laptop. Both should show the same things. Take the laptop's access away: within about a minute it can't manage anything.
6. **Getting back in.** Best tried in a spare user account or a virtual machine first: protect a test database there, delete `~/.bb` and the database, install again, choose "I already use Buddybackup" and type the 24 words. Take the old computer's place and get the files back.
7. **Void (runit).**
   - Server: run the installer as root. `sv status buddybackup` says `run`, also after a reboot.
   - Desktop: install as your own user. If it prints a command to start it at boot, run that and reboot. The app should show the computer as connected before you open anything else.
   - On Void with musl the app can't run, so the same controls open in the browser. Everything else is the same.
