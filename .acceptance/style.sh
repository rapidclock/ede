# style.sh dark|light : the default profile of both terminals. They are not running now.
if [ "$1" = dark ]; then T=Pro; BG=0; FG=0.85; else T=Basic; BG=1; FG=0; fi
defaults write com.apple.Terminal "Default Window Settings" -string $T
defaults write com.apple.Terminal "Startup Window Settings" -string $T
defaults write com.apple.Terminal NSQuitAlwaysKeepsWindows -bool false
[ "$1" = light ] && /tmp/venv/bin/python /tmp/acc/light.py > $ACC_OUT/light.txt 2>&1
c() { printf '{"Color Space":"sRGB","Red Component":%s,"Green Component":%s,"Blue Component":%s,"Alpha Component":1}' $1 $1 $1; }
cat > "$HOME/Library/Application Support/iTerm2/DynamicProfiles/acc.json" <<J
{"Profiles":[{"Name":"acc","Guid":"acc-1","Disable Window Resizing":false,"Columns":120,"Rows":30,"Use Separate Colors for Light and Dark Mode":false,"Background Color":$(c $BG),"Foreground Color":$(c $FG),"Bold Color":$(c $FG),"Cursor Color":$(c 0.5),"Close Sessions On End":true}]}
J
