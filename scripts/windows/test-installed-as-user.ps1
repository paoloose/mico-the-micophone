# The administrator has already installed Mico and usbip-win2 on this disposable runner.
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or -not $env:RUNNER_TEMP) {
    throw 'This test creates a temporary local account on a GitHub Actions runner.'
}

$build = & cargo test --locked -p mico-daemon --test windows --no-run --message-format=json
if ($LASTEXITCODE -ne 0) { throw 'Building the Windows recording test failed' }
$test = $build | ForEach-Object { ConvertFrom-Json -InputObject $_ } | Where-Object {
    $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'windows' -and $_.executable
} | Select-Object -ExpandProperty executable -Last 1
if (-not $test) { throw 'Cargo did not report the Windows recording test executable' }

$id = [guid]::NewGuid().ToString('N')
$userName = "MicoCi-$($id.Substring(0, 8))"
$password = ConvertTo-SecureString "A9!$([guid]::NewGuid().ToString('N'))" -AsPlainText -Force
$work = Join-Path $env:RUNNER_TEMP $userName
$testProcess = $null
$user = $null
try {
    $user = New-LocalUser -Name $userName -Password $password
    $usersGroup = 'S-1-5-32-545'
    if (-not (Get-LocalGroupMember -SID $usersGroup | Where-Object SID -eq $user.SID)) {
        Add-LocalGroupMember -SID $usersGroup -Member $user
    }
    New-Item -ItemType Directory $work | Out-Null
    & icacls $work /grant ("*{0}:(OI)(CI)M" -f $user.SID) | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not share the test directory with the standard user' }
    Copy-Item $test (Join-Path $work 'windows-test.exe')
    @'
param([Parameter(Mandatory)][string]$ExpectedSid)
$ErrorActionPreference = 'Stop'
$log = Join-Path $PSScriptRoot 'record.log'
try {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    if ($identity.User.Value -ne $ExpectedSid -or
        $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw "Unexpected test identity: $($identity.Name)"
    }
    "Running the installed recording test as standard user $($identity.Name)" | Set-Content $log

    # The temporary account grants desktop apps access to its synthetic microphone.
    $micStore = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone'
    foreach ($key in $micStore, "$micStore\NonPackaged") {
        New-Item -Path $key -Force | Out-Null
        Set-ItemProperty -Path $key -Name Value -Value Allow
    }
    $env:TEMP = $PSScriptRoot
    $env:TMP = $PSScriptRoot
    $env:MICO_WINDOWS_E2E = '1'
    $env:MICO_BIN_DIR = 'C:\Program Files\Mico'
    & "$PSScriptRoot\windows-test.exe" a_clip_reaches_an_app_recording_mico_mic --exact --nocapture *>> $log
    exit $LASTEXITCODE
} catch {
    $_ | Out-String | Add-Content $log
    exit 1
}
'@ | Set-Content (Join-Path $work 'record.ps1') -Encoding utf8

    $credential = [pscredential]::new("$env:COMPUTERNAME\$userName", $password)
    $testProcess = Start-Process -FilePath (Join-Path $PSHOME 'pwsh.exe') -Credential $credential `
        -LoadUserProfile -WorkingDirectory $work -PassThru `
        -ArgumentList @('-NoProfile', '-NonInteractive', '-File', "`"$work\record.ps1`"", $user.SID.Value)
    if (-not $testProcess.WaitForExit(240000)) { throw 'The standard-user recording test timed out' }
    if ($testProcess.ExitCode -ne 0) { throw "The standard-user recording test exited with $($testProcess.ExitCode)" }
} finally {
    if ($testProcess -and -not $testProcess.HasExited) { Stop-Process -Id $testProcess.Id }
    $log = Join-Path $work 'record.log'
    if (Test-Path $log) { Get-Content $log }
    if ($user) { Remove-LocalUser -SID $user.SID }
    if (Test-Path $work) { Remove-Item $work -Recurse -Force }
}
