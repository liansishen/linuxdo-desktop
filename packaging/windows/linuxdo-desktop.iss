; Linux.do Desktop Inno Setup 64 位安装脚本
; 支持无管理员权限下当前用户目录安装、桌面快捷方式及 discourse:// 与 linuxdo-desktop:// 深链协议注册

#ifndef MyAppVersion
  #define MyAppVersion "0.9.0"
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

  { 须与 crates/core/src/deeplink.rs 中的 %LOCALAPPDATA%\LinuxDoDesktop\registry-coord.v1.lock 保持严格一致 }
  REGISTRY_COORD_LOCK_DIR = 'LinuxDoDesktop';
  REGISTRY_COORD_LOCK_FILENAME = 'registry-coord.v1.lock';
  REGISTRY_COORD_WAIT_TIMEOUT_MS = 15000;
  REGISTRY_COORD_POLL_STEP_MS = 15;
  REGISTRY_COORD_MUTEX_NAME = 'Local\LinuxDo.Desktop.RegistryCoord.v1';
  LD_WIN32_WAIT_OBJECT_0 = $00000000;
  LD_WIN32_WAIT_ABANDONED = $00000080;

  LD_WIN32_GENERIC_READ = $80000000;
  LD_WIN32_GENERIC_WRITE = $40000000;
  LD_WIN32_FILE_SHARE_READ = $00000001;
  LD_WIN32_FILE_SHARE_WRITE = $00000002;
  LD_WIN32_FILE_SHARE_DELETE = $00000004;
  LD_WIN32_OPEN_ALWAYS = 4;
  LD_WIN32_FILE_ATTRIBUTE_NORMAL = $00000080;
  LD_WIN32_INVALID_HANDLE_VALUE = $FFFFFFFF;

  LD_WIN32_LOCKFILE_FAIL_IMMEDIATELY = $00000001;
  LD_WIN32_LOCKFILE_EXCLUSIVE_LOCK = $00000002;
  LD_WIN32_ERROR_LOCK_VIOLATION = 33;

type
  TLdWin32Overlapped = record
    Internal: THandle;
    InternalHigh: THandle;
    Offset: Cardinal;
    OffsetHigh: Cardinal;
    hEvent: THandle;
  end;

function LdWin32CreateFileW(
  lpFileName: String;
  dwDesiredAccess: Cardinal;
  dwShareMode: Cardinal;
  lpSecurityAttributes: THandle;
  dwCreationDisposition: Cardinal;
  dwFlagsAndAttributes: Cardinal;
  hTemplateFile: THandle): THandle;
  external 'CreateFileW@kernel32.dll stdcall';
function LdWin32LockFileEx(
  hFile: THandle;
  dwFlags: Cardinal;
  dwReserved: Cardinal;
  nNumberOfBytesToLockLow: Cardinal;
  nNumberOfBytesToLockHigh: Cardinal;
  var lpOverlapped: TLdWin32Overlapped): BOOL;
  external 'LockFileEx@kernel32.dll stdcall';
function LdWin32UnlockFileEx(
  hFile: THandle;
  dwReserved: Cardinal;
  nNumberOfBytesToUnlockLow: Cardinal;
  nNumberOfBytesToUnlockHigh: Cardinal;
  var lpOverlapped: TLdWin32Overlapped): BOOL;
  external 'UnlockFileEx@kernel32.dll stdcall';
function LdWin32CloseHandle(hObject: THandle): BOOL;
  external 'CloseHandle@kernel32.dll stdcall';
function LdWin32GetTickCount(): Cardinal;
  external 'GetTickCount@kernel32.dll stdcall';
function LdWin32CreateMutexW(lpMutexAttributes: THandle; bInitialOwner: BOOL; lpName: String): THandle;
  external 'CreateMutexW@kernel32.dll stdcall';
function LdWin32WaitForSingleObject(hHandle: THandle; dwMilliseconds: Cardinal): Cardinal;
  external 'WaitForSingleObject@kernel32.dll stdcall';
function LdWin32ReleaseMutex(hMutex: THandle): BOOL;
  external 'ReleaseMutex@kernel32.dll stdcall';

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
  RegistryCoordLockHandle: THandle;
  RegistryCoordLockHeld: Boolean;
  RegistryCoordMutexHandle: THandle;

procedure InitZeroOverlapped(var Ov: TLdWin32Overlapped);
begin
  Ov.Internal := 0;
  Ov.InternalHigh := 0;
  Ov.Offset := 0;
  Ov.OffsetHigh := 0;
  Ov.hEvent := 0;
end;

function GetRegistryCoordLockPath(): String;
var
  LocalAppDataDir: String;
begin
  Result := '';
  LocalAppDataDir := Trim(ExpandConstant('{localappdata}'));
  if Length(LocalAppDataDir) = 0 then
    Exit;
  Result := AddBackslash(LocalAppDataDir) + REGISTRY_COORD_LOCK_DIR + '\' + REGISTRY_COORD_LOCK_FILENAME;
end;

function AcquireRegistryCoordLock(var OutHandle: THandle): Boolean;
var
  LockPath: String;
  LockDir: String;
  StartTick: Cardinal;
  NowTick: Cardinal;
  ElapsedMs: Cardinal;
  LastErr: Longint;
  Overlapped: TLdWin32Overlapped;
begin
  Result := False;
  OutHandle := 0;
  LockPath := GetRegistryCoordLockPath();
  if Length(LockPath) = 0 then
    Exit;

  LockDir := ExtractFileDir(LockPath);
  if (Length(LockDir) = 0) or (not ForceDirectories(LockDir)) then
    Exit;

  OutHandle := LdWin32CreateFileW(
    LockPath,
    LD_WIN32_GENERIC_READ or LD_WIN32_GENERIC_WRITE,
    LD_WIN32_FILE_SHARE_READ or LD_WIN32_FILE_SHARE_WRITE or LD_WIN32_FILE_SHARE_DELETE,
    0,
    LD_WIN32_OPEN_ALWAYS,
    LD_WIN32_FILE_ATTRIBUTE_NORMAL,
    0
  );
  if (OutHandle = 0) or (OutHandle = LD_WIN32_INVALID_HANDLE_VALUE) then
  begin
    OutHandle := 0;
    Exit;
  end;

  StartTick := LdWin32GetTickCount();
  while True do
  begin
    InitZeroOverlapped(Overlapped);
    if LdWin32LockFileEx(
      OutHandle,
      LD_WIN32_LOCKFILE_EXCLUSIVE_LOCK or LD_WIN32_LOCKFILE_FAIL_IMMEDIATELY,
      0,
      1,
      0,
      Overlapped
    ) then
    begin
      Result := True;
      Exit;
    end;

    LastErr := DLLGetLastError();
    if LastErr <> LD_WIN32_ERROR_LOCK_VIOLATION then
    begin
      LdWin32CloseHandle(OutHandle);
      OutHandle := 0;
      Exit;
    end;

    NowTick := LdWin32GetTickCount();
    if NowTick >= StartTick then
      ElapsedMs := NowTick - StartTick
    else
      ElapsedMs := ($FFFFFFFF - StartTick) + NowTick + 1;

    if ElapsedMs >= REGISTRY_COORD_WAIT_TIMEOUT_MS then
    begin
      LdWin32CloseHandle(OutHandle);
      OutHandle := 0;
      Exit;
    end;

    Sleep(REGISTRY_COORD_POLL_STEP_MS);
  end;
end;

procedure ReleaseRegistryCoordLock(const LockHandle: THandle; const Held: Boolean);
var
  Overlapped: TLdWin32Overlapped;
begin
  if (LockHandle <> 0) and (LockHandle <> LD_WIN32_INVALID_HANDLE_VALUE) then
  begin
    if Held then
    begin
      InitZeroOverlapped(Overlapped);
      LdWin32UnlockFileEx(LockHandle, 0, 1, 0, Overlapped);
    end;
    LdWin32CloseHandle(LockHandle);
  end;
end;

function AcquireGlobalRegistryCoordLock(): Boolean;
var
  WaitResult: Cardinal;
  StartTick, Elapsed: Cardinal;
begin
  if RegistryCoordLockHeld then
  begin
    Result := True;
    Exit;
  end;
  Result := False;
  StartTick := LdWin32GetTickCount();
  if not AcquireRegistryCoordLock(RegistryCoordLockHandle) then
    Exit;
  RegistryCoordMutexHandle := LdWin32CreateMutexW(0, False, REGISTRY_COORD_MUTEX_NAME);
  if RegistryCoordMutexHandle <> 0 then
  begin
    Elapsed := LdWin32GetTickCount() - StartTick;
    if Elapsed >= REGISTRY_COORD_WAIT_TIMEOUT_MS then
      Elapsed := REGISTRY_COORD_WAIT_TIMEOUT_MS;
    WaitResult := LdWin32WaitForSingleObject(RegistryCoordMutexHandle, REGISTRY_COORD_WAIT_TIMEOUT_MS - Elapsed);
    if (WaitResult = LD_WIN32_WAIT_OBJECT_0) or (WaitResult = LD_WIN32_WAIT_ABANDONED) then
    begin
      RegistryCoordLockHeld := True;
      Result := True;
      Exit;
    end;
    LdWin32CloseHandle(RegistryCoordMutexHandle);
    RegistryCoordMutexHandle := 0;
  end;
  ReleaseRegistryCoordLock(RegistryCoordLockHandle, True);
  RegistryCoordLockHandle := 0;
end;

procedure ReleaseGlobalRegistryCoordLock();
begin
  if RegistryCoordMutexHandle <> 0 then
  begin
    LdWin32ReleaseMutex(RegistryCoordMutexHandle);
    LdWin32CloseHandle(RegistryCoordMutexHandle);
    RegistryCoordMutexHandle := 0;
  end;
  if RegistryCoordLockHeld then
  begin
    ReleaseRegistryCoordLock(RegistryCoordLockHandle, True);
    RegistryCoordLockHandle := 0;
    RegistryCoordLockHeld := False;
  end;
end;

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

  // 快照 A 对应该共享键记录的目标可执行文件此刻必须在磁盘上仍然存在。
  if (Length(SnapshotExe) = 0) or (not FileExists(SnapshotExe)) then
    Exit;

  RootSubkey := GetEntryRootSubkey(EntryKind);
  if Length(RootSubkey) = 0 then
    Exit;

  CurrentExe := ResolveEntryTargetExe(EntryKind);
  // 按单个共享键独立判断：若该键此刻已指向有效的外部副本 B，保持 B 不动。
  if IsExternalExistingExe(CurrentExe, InstalledExe) then
    Exit;

  // 仅当该共享键此刻缺失，或仍指向本次被卸载且已被删除的 {app} 时，才独立恢复该键。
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

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssInstall then
  begin
    if not AcquireGlobalRegistryCoordLock() then
    begin
      Log('Failed to acquire cross-session registry coordination file lock before install; aborting setup.');
      if not WizardSilent then
        MsgBox(
          '无法获取注册表协调锁（可能有另一份 Linux.do Desktop 实例正在更新快捷方式或协议注册）。请关闭相关进程后重试安装。',
          mbError,
          MB_OK
        );
      Abort;
    end;
  end
  else if CurStep = ssPostInstall then
  begin
    ReleaseGlobalRegistryCoordLock();
  end;
end;

procedure DeinitializeSetup();
begin
  ReleaseGlobalRegistryCoordLock();
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  InstalledExe: String;
  CurDiscourseExe, CurLinuxDoExe, CurAumidExe: String;
begin
  InstalledExe := NormalizeWinPath(ExpandConstant('{app}\{#MyAppExeName}'));

  if CurUninstallStep = usUninstall then
  begin
    if not AcquireGlobalRegistryCoordLock() then
    begin
      Log('Failed to acquire cross-session registry coordination file lock before uninstall; aborting uninstall.');
      if not UninstallSilent then
        MsgBox(
          '无法获取注册表协调锁（可能有另一份 Linux.do Desktop 实例正在更新快捷方式或协议注册）。请关闭相关进程后重试卸载。',
          mbError,
          MB_OK
        );
      Abort;
    end;

    ClearPreservedRegistryState();
    if Length(InstalledExe) > 0 then
    begin
      CurDiscourseExe := ResolveProtocolKeyTargetExe('discourse');
      CurLinuxDoExe := ResolveProtocolKeyTargetExe('linuxdo-desktop');
      CurAumidExe := ResolveAumidKeyTargetExe();

      if IsExternalExistingExe(CurDiscourseExe, InstalledExe) then
      begin
        SnapshotDiscourseExe := CurDiscourseExe;
        SnapshotRegistryTree(SHARED_ENTRY_DISCOURSE, 'Software\Classes\discourse');
      end;
      if IsExternalExistingExe(CurLinuxDoExe, InstalledExe) then
      begin
        SnapshotLinuxDoExe := CurLinuxDoExe;
        SnapshotRegistryTree(SHARED_ENTRY_LINUXDO, 'Software\Classes\linuxdo-desktop');
      end;
      if IsExternalExistingExe(CurAumidExe, InstalledExe) then
      begin
        SnapshotAumidExe := CurAumidExe;
        SnapshotRegistryTree(SHARED_ENTRY_AUMID, 'Software\Classes\AppUserModelId\LinuxDo.Desktop');
      end;
    end;
    { 注意：此处严禁释放协调锁；须跨 Inno 原生日志删键阶段一直持有至 usPostUninstall 恢复完毕 }
  end
  else if CurUninstallStep = usPostUninstall then
  begin
    if not RegistryCoordLockHeld then
    begin
      if not AcquireGlobalRegistryCoordLock() then
      begin
        Log('Failed to hold/acquire cross-session registry coordination file lock in usPostUninstall; skipping registry mutations.');
        ClearPreservedRegistryState();
        Exit;
      end;
    end;

    try
      if Length(InstalledExe) > 0 then
      begin
        CleanupProtocolKeyIfOwned('discourse', InstalledExe);
        CleanupProtocolKeyIfOwned('linuxdo-desktop', InstalledExe);
        CleanupAumidKeyIfOwned(InstalledExe);
        RestorePreservedRegistryEntriesSafe(InstalledExe);
      end;
      ClearPreservedRegistryState();
    finally
      ReleaseGlobalRegistryCoordLock();
    end;
  end;
end;

procedure DeinitializeUninstall();
begin
  ReleaseGlobalRegistryCoordLock();
end;
