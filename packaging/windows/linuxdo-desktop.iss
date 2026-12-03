; Linux.do Desktop Inno Setup 64 位安装脚本
; 支持无管理员权限下当前用户目录安装、桌面快捷方式及 discourse:// 与 linuxdo-desktop:// 深链协议注册

#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif

#ifndef MyAppExeName
  #define MyAppExeName "linuxdo-desktop.exe"
#endif

#ifndef DistDir
  #define DistDir "..\..\dist\portable"
#endif

[Setup]
AppId={{8E9B3C4E-6F21-4B59-9B07-2E1A93D1C0B4}
AppName=Linux.do Desktop
AppVersion={#MyAppVersion}
AppPublisher=Linux.do Community Client
AppSupportURL=https://linux.do
DefaultDirName={autopf}\Linux.do Desktop
DefaultGroupName=Linux.do Desktop
DisableProgramGroupPage=yes
OutputDir=..\..\dist
OutputBaseFilename=linuxdo-desktop-v{#MyAppVersion}-windows-x64-setup
SetupIconFile=..\..\crates\app\assets\app_icon.ico
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
UninstallDisplayIcon={app}\{#MyAppExeName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式(&D)"; GroupDescription: "附加任务:"; Flags: unchecked
Name: "deeplink"; Description: "注册 discourse:// 与 linuxdo-desktop:// 深链协议"; GroupDescription: "附加任务:"

[Files]
Source: "{#DistDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#DistDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Linux.do Desktop"; Filename: "{app}\{#MyAppExeName}"; AppUserModelID: "LinuxDo.Desktop"
Name: "{autodesktop}\Linux.do Desktop"; Filename: "{app}\{#MyAppExeName}"; AppUserModelID: "LinuxDo.Desktop"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Classes\discourse"; ValueType: string; ValueName: ""; ValueData: "URL:Discourse Protocol"; Flags: uninsdeletekey; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\discourse"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\discourse\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"",0"; Flags: uninsdeletekey; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\discourse\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Flags: uninsdeletekey; Tasks: deeplink

Root: HKCU; Subkey: "Software\Classes\linuxdo-desktop"; ValueType: string; ValueName: ""; ValueData: "URL:Linux.do Desktop Protocol"; Flags: uninsdeletekey; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\linuxdo-desktop"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Flags: uninsdeletekey; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\linuxdo-desktop\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"",0"; Flags: uninsdeletekey; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\linuxdo-desktop\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Flags: uninsdeletekey; Tasks: deeplink

Root: HKCU; Subkey: "Software\Classes\AppUserModelId\LinuxDo.Desktop"; ValueType: string; ValueName: "DisplayName"; ValueData: "Linux.do Desktop"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\LinuxDo.Desktop"; ValueType: string; ValueName: "IconUri"; ValueData: "{app}\{#MyAppExeName}"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\LinuxDo.Desktop"; ValueType: dword; ValueName: "ShowInSettings"; ValueData: "1"; Flags: uninsdeletekey

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "启动 Linux.do Desktop"; Flags: nowait postinstall skipifsilent
