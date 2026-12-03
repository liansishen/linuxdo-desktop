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
; AppUserModelToastActivatorCLSID 须与 crates/core/src/notifications.rs 中的 TOAST_ACTIVATOR_CLSID 严格一致，
; 用于 Windows 动作中心留存经典协议激活 Toast；实际点击仍走 XML activationType="protocol"。
Name: "{autoprograms}\Linux.do Desktop"; Filename: "{app}\{#MyAppExeName}"; AppUserModelID: "LinuxDo.Desktop"; AppUserModelToastActivatorCLSID: "D4A7C21E-9B45-4F8A-8E13-7B2C9A4F6D18"
Name: "{autodesktop}\Linux.do Desktop"; Filename: "{app}\{#MyAppExeName}"; AppUserModelID: "LinuxDo.Desktop"; AppUserModelToastActivatorCLSID: "D4A7C21E-9B45-4F8A-8E13-7B2C9A4F6D18"; Tasks: desktopicon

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
const
  REG_BACKUP_STRING = 1;
  REG_BACKUP_DWORD = 2;
  REG_BACKUP_MULTI_STRING = 3;
  REG_BACKUP_BINARY = 4;

  SHARED_ENTRY_DISCOURSE = 0;
  SHARED_ENTRY_LINUXDO = 1;
  SHARED_ENTRY_AUMID = 2;

type
  TRegBackupValue = record
    EntryKind: Integer;
    Subkey: String;
    ValueName: String;
    ValueKind: Integer;
    StrValue: String;
    DWordValue: Cardinal;
    BinValue: AnsiString;
  end;
  TRegBackupValueArray = array of TRegBackupValue;

var
  PreservedRegistryValues: TRegBackupValueArray;
  SnapshotDiscourseExe: String;
  SnapshotLinuxDoExe: String;
  SnapshotAumidExe: String;
  OrigDiscourseExe: String;
  OrigLinuxDoExe: String;
  OrigAumidExe: String;

function NormalizeWinPath(const RawPath: String): String;
var
  S: String;
begin
  S := Trim(RawPath);
  if (Length(S) >= 2) and (S[1] = '"') and (S[Length(S)] = '"') then
    S := Copy(S, 2, Length(S) - 2);
  S := Trim(S);
  StringChangeEx(S, '/', '\', True);
  if CompareText(Copy(S, 1, 8), '\\?\UNC\') = 0 then
    S := '\\' + Copy(S, 9, Length(S) - 8)
  else if CompareText(Copy(S, 1, 4), '\\?\') = 0 then
    Delete(S, 1, 4);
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

function ResolveProtocolKeyTargetExe(const Scheme: String): String;
var
  RootSubkey: String;
  CmdValue: String;
  IconValue: String;
begin
  Result := '';
  RootSubkey := 'Software\Classes\' + Scheme;
  if RegQueryStringValue(HKCU, RootSubkey + '\shell\open\command', '', CmdValue) then
  begin
    Result := ExtractCommandExePath(CmdValue);
    if Length(Result) > 0 then
      Exit;
  end;
  if RegQueryStringValue(HKCU, RootSubkey + '\DefaultIcon', '', IconValue) then
    Result := ExtractDefaultIconExePath(IconValue);
end;

function ResolveAumidKeyTargetExe(): String;
var
  IconUri: String;
begin
  Result := '';
  if RegQueryStringValue(HKCU, 'Software\Classes\AppUserModelId\LinuxDo.Desktop', 'IconUri', IconUri) then
    Result := NormalizeWinPath(IconUri);
end;

procedure CleanupProtocolKeyIfOwned(const Scheme, InstalledExe: String);
var
  TargetExe: String;
begin
  TargetExe := ResolveProtocolKeyTargetExe(Scheme);
  if (Length(TargetExe) > 0) and (CompareText(TargetExe, InstalledExe) = 0) then
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\' + Scheme);
end;

procedure CleanupAumidKeyIfOwned(const InstalledExe: String);
var
  TargetExe: String;
begin
  TargetExe := ResolveAumidKeyTargetExe();
  if (Length(TargetExe) > 0) and (CompareText(TargetExe, InstalledExe) = 0) then
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\AppUserModelId\LinuxDo.Desktop');
end;

function IsExternalExistingExe(const CandidateExe, InstalledExe: String): Boolean;
begin
  Result := (Length(CandidateExe) > 0) and
            (CompareText(CandidateExe, InstalledExe) <> 0) and
            FileExists(CandidateExe);
end;

function GetEntryRootSubkey(const EntryKind: Integer): String;
begin
  case EntryKind of
    SHARED_ENTRY_DISCOURSE:
      Result := 'Software\Classes\discourse';
    SHARED_ENTRY_LINUXDO:
      Result := 'Software\Classes\linuxdo-desktop';
    SHARED_ENTRY_AUMID:
      Result := 'Software\Classes\AppUserModelId\LinuxDo.Desktop';
  else
    Result := '';
  end;
end;

function ResolveEntryTargetExe(const EntryKind: Integer): String;
begin
  case EntryKind of
    SHARED_ENTRY_DISCOURSE:
      Result := ResolveProtocolKeyTargetExe('discourse');
    SHARED_ENTRY_LINUXDO:
      Result := ResolveProtocolKeyTargetExe('linuxdo-desktop');
    SHARED_ENTRY_AUMID:
      Result := ResolveAumidKeyTargetExe();
  else
    Result := '';
  end;
end;

procedure ClearPreservedRegistryState();
begin
  SetArrayLength(PreservedRegistryValues, 0);
  SnapshotDiscourseExe := '';
  SnapshotLinuxDoExe := '';
  SnapshotAumidExe := '';
  OrigDiscourseExe := '';
  OrigLinuxDoExe := '';
  OrigAumidExe := '';
end;

procedure AppendRegBackupValue(
  const EntryKind: Integer;
  const Subkey, ValueName: String;
  const ValueKind: Integer;
  const StrValue: String;
  const DWordValue: Cardinal;
  const BinValue: AnsiString);
var
  Idx: Integer;
begin
  Idx := GetArrayLength(PreservedRegistryValues);
  SetArrayLength(PreservedRegistryValues, Idx + 1);
  PreservedRegistryValues[Idx].EntryKind := EntryKind;
  PreservedRegistryValues[Idx].Subkey := Subkey;
  PreservedRegistryValues[Idx].ValueName := ValueName;
  PreservedRegistryValues[Idx].ValueKind := ValueKind;
  PreservedRegistryValues[Idx].StrValue := StrValue;
  PreservedRegistryValues[Idx].DWordValue := DWordValue;
  PreservedRegistryValues[Idx].BinValue := BinValue;
end;

procedure BackupSingleRegValue(const EntryKind: Integer; const Subkey, ValueName: String);
var
  StrVal: String;
  DWordVal: Cardinal;
  BinVal: AnsiString;
begin
  if RegQueryDWordValue(HKCU, Subkey, ValueName, DWordVal) then
  begin
    AppendRegBackupValue(EntryKind, Subkey, ValueName, REG_BACKUP_DWORD, '', DWordVal, '');
    Exit;
  end;

  if RegQueryStringValue(HKCU, Subkey, ValueName, StrVal) then
  begin
    AppendRegBackupValue(EntryKind, Subkey, ValueName, REG_BACKUP_STRING, StrVal, 0, '');
    Exit;
  end;

  if RegQueryMultiStringValue(HKCU, Subkey, ValueName, StrVal) then
  begin
    AppendRegBackupValue(EntryKind, Subkey, ValueName, REG_BACKUP_MULTI_STRING, StrVal, 0, '');
    Exit;
  end;

  if RegQueryBinaryValue(HKCU, Subkey, ValueName, BinVal) then
    AppendRegBackupValue(EntryKind, Subkey, ValueName, REG_BACKUP_BINARY, '', 0, BinVal);
end;

procedure SnapshotRegistryTree(const EntryKind: Integer; const Subkey: String);
var
  ValueNames: TArrayOfString;
  SubkeyNames: TArrayOfString;
  I: Integer;
  HasDefaultInNames: Boolean;
begin
  if not RegKeyExists(HKCU, Subkey) then
    Exit;

  HasDefaultInNames := False;
  if RegGetValueNames(HKCU, Subkey, ValueNames) then
  begin
    for I := 0 to GetArrayLength(ValueNames) - 1 do
    begin
      if ValueNames[I] = '' then
        HasDefaultInNames := True;
      BackupSingleRegValue(EntryKind, Subkey, ValueNames[I]);
    end;
  end;

  if not HasDefaultInNames then
    BackupSingleRegValue(EntryKind, Subkey, '');

  if RegGetSubkeyNames(HKCU, Subkey, SubkeyNames) then
  begin
    for I := 0 to GetArrayLength(SubkeyNames) - 1 do
      SnapshotRegistryTree(EntryKind, Subkey + '\' + SubkeyNames[I]);
  end;
end;

function HasEntryBackupValues(const EntryKind: Integer): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 0 to GetArrayLength(PreservedRegistryValues) - 1 do
  begin
    if PreservedRegistryValues[I].EntryKind = EntryKind then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

function IsEntryNewlyTakenOverByExternalValidExe(
  const EntryKind: Integer;
  const InstalledExe, OrigExe: String): Boolean;
var
  CurrentExe: String;
begin
  Result := False;
  CurrentExe := ResolveEntryTargetExe(EntryKind);
  if IsExternalExistingExe(CurrentExe, InstalledExe) then
  begin
    if (Length(OrigExe) = 0) or (CompareText(CurrentExe, OrigExe) <> 0) then
      Result := True;
  end;
end;

function HasAnyNewExternalTakeover(const InstalledExe: String): Boolean;
begin
  Result :=
    IsEntryNewlyTakenOverByExternalValidExe(SHARED_ENTRY_DISCOURSE, InstalledExe, OrigDiscourseExe) or
    IsEntryNewlyTakenOverByExternalValidExe(SHARED_ENTRY_LINUXDO, InstalledExe, OrigLinuxDoExe) or
    IsEntryNewlyTakenOverByExternalValidExe(SHARED_ENTRY_AUMID, InstalledExe, OrigAumidExe);
end;

function ShouldRestorePreservedEntry(
  const EntryKind: Integer;
  const InstalledExe, SnapshotExe: String): Boolean;
var
  RootSubkey: String;
  KeyExists: Boolean;
  CurrentExe: String;
  IsMissingOrStaleSelf: Boolean;
begin
  Result := False;

  if not HasEntryBackupValues(EntryKind) then
    Exit;

  // 若卸载期间已有其它有效副本 B 刚刚接管任意共享入口，绝对保留新归属 B，防止覆盖或撕裂。
  if HasAnyNewExternalTakeover(InstalledExe) then
    Exit;

  // 快照 A 原记录的目标可执行文件此刻必须在磁盘上仍然存在。
  if (Length(SnapshotExe) = 0) or (not FileExists(SnapshotExe)) then
    Exit;

  RootSubkey := GetEntryRootSubkey(EntryKind);
  if Length(RootSubkey) = 0 then
    Exit;

  CurrentExe := ResolveEntryTargetExe(EntryKind);
  // 若该入口此刻已指向有效的外部副本，绝对保留当前有效归属。
  if IsExternalExistingExe(CurrentExe, InstalledExe) then
    Exit;

  // 仅当对应注册表键此刻缺失，或仅残留指向本次被卸载且已被删的 {app} 时，才允许回放恢复。
  KeyExists := RegKeyExists(HKCU, RootSubkey);
  IsMissingOrStaleSelf := not KeyExists;
  if KeyExists and (Length(CurrentExe) > 0) then
  begin
    if (CompareText(CurrentExe, InstalledExe) = 0) and (not FileExists(InstalledExe)) then
      IsMissingOrStaleSelf := True;
  end;

  Result := IsMissingOrStaleSelf;
end;

procedure RestorePreservedEntryIfSafe(
  const EntryKind: Integer;
  const InstalledExe, SnapshotExe: String);
var
  I: Integer;
  RootSubkey: String;
begin
  if not ShouldRestorePreservedEntry(EntryKind, InstalledExe, SnapshotExe) then
    Exit;

  RootSubkey := GetEntryRootSubkey(EntryKind);
  if (Length(RootSubkey) > 0) and RegKeyExists(HKCU, RootSubkey) then
    RegDeleteKeyIncludingSubkeys(HKCU, RootSubkey);

  for I := 0 to GetArrayLength(PreservedRegistryValues) - 1 do
  begin
    if PreservedRegistryValues[I].EntryKind = EntryKind then
    begin
      case PreservedRegistryValues[I].ValueKind of
        REG_BACKUP_STRING:
          RegWriteStringValue(
            HKCU,
            PreservedRegistryValues[I].Subkey,
            PreservedRegistryValues[I].ValueName,
            PreservedRegistryValues[I].StrValue
          );
        REG_BACKUP_DWORD:
          RegWriteDWordValue(
            HKCU,
            PreservedRegistryValues[I].Subkey,
            PreservedRegistryValues[I].ValueName,
            PreservedRegistryValues[I].DWordValue
          );
        REG_BACKUP_MULTI_STRING:
          RegWriteMultiStringValue(
            HKCU,
            PreservedRegistryValues[I].Subkey,
            PreservedRegistryValues[I].ValueName,
            PreservedRegistryValues[I].StrValue
          );
        REG_BACKUP_BINARY:
          RegWriteBinaryValue(
            HKCU,
            PreservedRegistryValues[I].Subkey,
            PreservedRegistryValues[I].ValueName,
            PreservedRegistryValues[I].BinValue
          );
      end;
    end;
  end;
end;

procedure RestorePreservedRegistryEntriesSafe(const InstalledExe: String);
begin
  RestorePreservedEntryIfSafe(SHARED_ENTRY_DISCOURSE, InstalledExe, SnapshotDiscourseExe);
  RestorePreservedEntryIfSafe(SHARED_ENTRY_LINUXDO, InstalledExe, SnapshotLinuxDoExe);
  RestorePreservedEntryIfSafe(SHARED_ENTRY_AUMID, InstalledExe, SnapshotAumidExe);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  InstalledExe: String;
begin
  InstalledExe := NormalizeWinPath(ExpandConstant('{app}\{#MyAppExeName}'));

  if CurUninstallStep = usUninstall then
  begin
    ClearPreservedRegistryState();
    if Length(InstalledExe) > 0 then
    begin
      OrigDiscourseExe := ResolveProtocolKeyTargetExe('discourse');
      OrigLinuxDoExe := ResolveProtocolKeyTargetExe('linuxdo-desktop');
      OrigAumidExe := ResolveAumidKeyTargetExe();

      if IsExternalExistingExe(OrigDiscourseExe, InstalledExe) then
      begin
        SnapshotDiscourseExe := OrigDiscourseExe;
        SnapshotRegistryTree(SHARED_ENTRY_DISCOURSE, 'Software\Classes\discourse');
      end;
      if IsExternalExistingExe(OrigLinuxDoExe, InstalledExe) then
      begin
        SnapshotLinuxDoExe := OrigLinuxDoExe;
        SnapshotRegistryTree(SHARED_ENTRY_LINUXDO, 'Software\Classes\linuxdo-desktop');
      end;
      if IsExternalExistingExe(OrigAumidExe, InstalledExe) then
      begin
        SnapshotAumidExe := OrigAumidExe;
        SnapshotRegistryTree(SHARED_ENTRY_AUMID, 'Software\Classes\AppUserModelId\LinuxDo.Desktop');
      end;
    end;
  end
  else if CurUninstallStep = usPostUninstall then
  begin
    if Length(InstalledExe) > 0 then
    begin
      CleanupProtocolKeyIfOwned('discourse', InstalledExe);
      CleanupProtocolKeyIfOwned('linuxdo-desktop', InstalledExe);
      CleanupAumidKeyIfOwned(InstalledExe);
      RestorePreservedRegistryEntriesSafe(InstalledExe);
    end;
    ClearPreservedRegistryState();
  end;
end;
