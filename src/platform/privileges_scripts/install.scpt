on run {daemon_file, agent_file, user}

  set prefs_dir to "/Users/" & user & "/Library/Preferences/com.idesk.iDesk/"
  set prefs_toml to quoted form of (prefs_dir & "iDesk.toml")
  set prefs2_toml to quoted form of (prefs_dir & "iDesk2.toml")

  set sh1 to "echo " & quoted form of daemon_file & " > /Library/LaunchDaemons/com.idesk.tunnel_service.plist && chown root:wheel /Library/LaunchDaemons/com.idesk.tunnel_service.plist;"

  set sh2 to "echo " & quoted form of agent_file & " > /Library/LaunchAgents/com.idesk.tunnel_server.plist && chown root:wheel /Library/LaunchAgents/com.idesk.tunnel_server.plist;"

  set sh3 to "umask 077; /bin/mkdir -p /var/root/Library/Preferences/com.idesk.iDesk/ && /bin/cp -f " & prefs_toml & " /var/root/Library/Preferences/com.idesk.iDesk/;"

  set sh4 to "/bin/cp -f " & prefs2_toml & " /var/root/Library/Preferences/com.idesk.iDesk/;"

  set sh5 to "launchctl bootout system/com.idesk.tunnel_service 2>/dev/null || launchctl unload -w /Library/LaunchDaemons/com.idesk.tunnel_service.plist 2>/dev/null || true; launchctl bootstrap system /Library/LaunchDaemons/com.idesk.tunnel_service.plist 2>/dev/null || launchctl load -w /Library/LaunchDaemons/com.idesk.tunnel_service.plist;"

  set sh to sh1 & sh2 & sh3 & sh4 & sh5

  do shell script sh with prompt "iDesk wants to install daemon and agent" with administrator privileges
end run
