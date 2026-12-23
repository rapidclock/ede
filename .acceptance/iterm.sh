# Homebrew marks the download; macOS would ask before the first start.
xattr -dr com.apple.quarantine /Applications/iTerm.app
d="defaults write com.googlecode.iterm2"
$d OpenFileInNewWindows -bool true; $d OpenNoWindowsAtStartup -bool true; $d RunJobsInServers -bool false; $d NSQuitAlwaysKeepsWindows -bool false; $d PromptOnQuit -bool false; $d NoSyncTipsDisabled -bool true; $d SUEnableAutomaticChecks -bool false; $d SUHasLaunchedBefore -bool true
$d NoSyncOnboardingWindowHasBeenShown -bool true; $d NoSyncOnboardingWindowHasBeenShown34 -bool true; $d NoSyncPermissionToShowTip -bool false
$d NoSyncConfirmRunOpenFile -bool true; $d NoSyncConfirmRunOpenFile_selection -int 0; $d ReportRightClick -bool true
$d "Default Bookmark Guid" -string acc-1
mkdir -p "$HOME/Library/Application Support/iTerm2/DynamicProfiles"
strings -a /Applications/iTerm.app/Contents/MacOS/iTerm2 | grep -i -E 'ContextMenu|ConfirmRun|OK to run|ReportRight|Onboarding|Disable Window Resizing' | sort -u | head -80
