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
; 注意：discourse / linuxdo-desktop URL 协议与 AppUserModelId 属于安装版与便携版共享的 HKCU 入口。
; 严禁在此处设置 uninsdeletekey；卸载时的安全清理统一在下方 [Code] 中核对当前归属后再执行，避免误删便携版注册的入口。
Root: HKCU; Subkey: "Software\Classes\discourse"; ValueType: string; ValueName: ""; ValueData: "URL:Discourse Protocol"; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\discourse"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\discourse\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"",0"; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\discourse\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: deeplink

Root: HKCU; Subkey: "Software\Classes\linuxdo-desktop"; ValueType: string; ValueName: ""; ValueData: "URL:Linux.do Desktop Protocol"; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\linuxdo-desktop"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\linuxdo-desktop\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"",0"; Tasks: deeplink
Root: HKCU; Subkey: "Software\Classes\linuxdo-desktop\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#MyAppExeName}"" ""%1"""; Tasks: deeplink

Root: HKCU; Subkey: "Software\Classes\AppUserModelId\LinuxDo.Desktop"; ValueType: string; ValueName: "DisplayName"; ValueData: "Linux.do Desktop"
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\LinuxDo.Desktop"; ValueType: string; ValueName: "IconUri"; ValueData: "{app}\{#MyAppExeName}"
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\LinuxDo.Desktop"; ValueType: dword; ValueName: "ShowInSettings"; ValueData: "1"

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "启动 Linux.do Desktop"; Flags: nowait postinstall skipifsilent

[Code]
function NormalizeWinPath(const RawPath: String): String;
var
  S: String;
begin
  S := Trim(RawPath);
  if (Length(S) >= 2) and (S[1] = '"') and (S[Length(S)] = '"') then
    S := Copy(S, 2, Length(S) - 2);
  S := Trim(S);
  StringChangeEx(S, '/', '\', True);
  if (Length(S) > 3) and (S[Length(S)] = '\') then
    Delete(S, Length(S), 1);
  Result := S;
end;

function ExtractCommandExePath(const Cmd: String): String;
var
  Trimmed: String;
  EndQuote: Integer;
  ArgPos: Integer;
begin
  Trimmed := Trim(Cmd);
  Result := '';
  if Length(Trimmed) = 0 then
    Exit;
  if Trimmed[1] = '"' then
  begin
    Delete(Trimmed, 1, 1);
    EndQuote := Pos('"', Trimmed);
    if EndQuote > 0 then
      Result := NormalizeWinPath(Copy(Trimmed, 1, EndQuote - 1))
    else
      Result := NormalizeWinPath(Trimmed);
  end
  else
  begin
    ArgPos := Pos(' "%1"', Trimmed);
    if ArgPos > 0 then
      Result := NormalizeWinPath(Copy(Trimmed, 1, ArgPos - 1))
    else
    begin
      ArgPos := Pos(' %1', Trimmed);
      if ArgPos > 0 then
        Result := NormalizeWinPath(Copy(Trimmed, 1, ArgPos - 1))
      else
        Result := NormalizeWinPath(Trimmed);
    end;
  end;
end;

function ExtractDefaultIconExePath(const IconValue: String): String;
var
  S: String;
  CommaPos: Integer;
begin
  S := Trim(IconValue);
  CommaPos := Pos(',', S);
  if CommaPos > 0 then
    S := Copy(S, 1, CommaPos - 1);
  Result := NormalizeWinPath(S);
end;

procedure CleanupProtocolKeyIfOwned(const Scheme, InstalledExe: String);
var
  RootSubkey: String;
  CmdSubkey: String;
  IconSubkey: String;
  CmdValue: String;
  IconValue: String;
begin
  RootSubkey := 'Software\Classes\' + Scheme;
  CmdSubkey := RootSubkey + '\shell\open\command';
  IconSubkey := RootSubkey + '\DefaultIcon';

  if RegQueryStringValue(HKCU, CmdSubkey, '', CmdValue) then
  begin
    if CompareText(ExtractCommandExePath(CmdValue), InstalledExe) = 0 then
      RegDeleteKeyIncludingSubkeys(HKCU, RootSubkey);
    Exit;
  end;

  if RegQueryStringValue(HKCU, IconSubkey, '', IconValue) then
  begin
    if CompareText(ExtractDefaultIconExePath(IconValue), InstalledExe) = 0 then
      RegDeleteKeyIncludingSubkeys(HKCU, RootSubkey);
  end;
end;

procedure CleanupAumidKeyIfOwned(const InstalledExe: String);
var
  AumidSubkey: String;
  IconUri: String;
begin
  AumidSubkey := 'Software\Classes\AppUserModelId\LinuxDo.Desktop';
  if RegQueryStringValue(HKCU, AumidSubkey, 'IconUri', IconUri) then
  begin
    if CompareText(NormalizeWinPath(IconUri), InstalledExe) = 0 then
      RegDeleteKeyIncludingSubkeys(HKCU, AumidSubkey);
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  InstalledExe: String;
begin
  if CurUninstallStep = usPostUninstall then
  begin
    InstalledExe := NormalizeWinPath(ExpandConstant('{app}\{#MyAppExeName}'));
    if Length(InstalledExe) > 0 then
    begin
      CleanupProtocolKeyIfOwned('discourse', InstalledExe);
      CleanupProtocolKeyIfOwned('linuxdo-desktop', InstalledExe);
      CleanupAumidKeyIfOwned(InstalledExe);
    end;
  end;
end;
