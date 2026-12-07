on run {daemon_file, agent_file, user, sibling_plists}

  -- GIA: every "RustDesk" below is a template that correct_app_name() rewrites to the
  -- real app name ("GIA RD Admin" ...), which contains spaces. So every path/label is
  -- passed through `quoted form of`; unquoted, the shell split "com.carriez.GIA RD
  -- Admin_service.plist" at the space and the install silently wrote a file called
  -- "com.carriez.GIA".
  set daemon_plist to "/Library/LaunchDaemons/com.carriez.RustDesk_service.plist"
  set agent_plist to "/Library/LaunchAgents/com.carriez.RustDesk_server.plist"
  set daemon_label to "com.carriez.RustDesk_service"

  -- The Preferences folder uses the app name with spaces turned into dashes
  -- ("com.carriez.GIA-RD-Admin"); the config files inside keep the spaces.
  set prefs_folder to do shell script "printf %s " & quoted form of "com.carriez.RustDesk" & " | tr ' ' '-'"
  set prefs_dir to "/Users/" & user & "/Library/Preferences/" & prefs_folder & "/"
  set root_prefs_dir to "/var/root/Library/Preferences/" & prefs_folder & "/"
  set prefs_toml to prefs_dir & "RustDesk.toml"
  set prefs2_toml to prefs_dir & "RustDesk2.toml"

  set daemon_q to quoted form of daemon_plist
  set agent_q to quoted form of agent_plist

  set sh1 to "echo " & quoted form of daemon_file & " > " & daemon_q & " && chown root:wheel " & daemon_q & ";"

  set sh2 to "echo " & quoted form of agent_file & " > " & agent_q & " && chown root:wheel " & agent_q & ";"

  set sh3 to "mkdir -p " & quoted form of root_prefs_dir & ";"
  set sh3 to sh3 & "if [ -f " & quoted form of prefs_toml & " ]; then cp -f " & quoted form of prefs_toml & " " & quoted form of root_prefs_dir & "; fi;"

  set sh4 to "if [ -f " & quoted form of prefs2_toml & " ]; then cp -f " & quoted form of prefs2_toml & " " & quoted form of root_prefs_dir & "; fi;"

  set sh5 to "launchctl bootout " & quoted form of ("system/" & daemon_label) & " 2>/dev/null || launchctl unload -w " & daemon_q & " 2>/dev/null || true; launchctl bootstrap system " & daemon_q & " 2>/dev/null || launchctl load -w " & daemon_q & ";"

  -- GIA (RCOS-33): an Admin install stops the background registration of the GIA RD
  -- client on the same machine (same ID, different key pair, so the server would keep the
  -- wrong public key). sibling_plists is a newline-separated list of that client's daemon
  -- and agent plists, empty for non-Admin builds. Only the plists go; its app stays.
  set sh0 to ""
  repeat with p in paragraphs of sibling_plists
    set sibling_plist to contents of p
    if sibling_plist is not "" then
      set sq to quoted form of sibling_plist
      set sh0 to sh0 & "if [ -f " & sq & " ]; then launchctl bootout system " & sq & " 2>/dev/null; launchctl bootout gui/$(id -u " & quoted form of user & ") " & sq & " 2>/dev/null; launchctl unload -w " & sq & " 2>/dev/null; /bin/rm -f " & sq & "; fi;"
    end if
  end repeat

  set sh to sh0 & sh1 & sh2 & sh3 & sh4 & sh5

  do shell script sh with prompt "RustDesk wants to install daemon and agent" with administrator privileges
end run
