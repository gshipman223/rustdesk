-- GIA: quoted because the real app name contains spaces (see install.scpt).
set daemon_plist to "/Library/LaunchDaemons/com.carriez.RustDesk_service.plist"
set agent_plist to "/Library/LaunchAgents/com.carriez.RustDesk_server.plist"
set daemon_q to quoted form of daemon_plist
set sh1 to "launchctl unload -w " & daemon_q & ";"
set sh2 to "/bin/rm " & daemon_q & ";"
set sh3 to "/bin/rm " & quoted form of agent_plist & ";"

set sh to sh1 & sh2 & sh3
do shell script sh with prompt "RustDesk wants to unload daemon" with administrator privileges
