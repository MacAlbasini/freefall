# Le as linhas 'say: "..."' que o freefall escreve no stdout e fala-as
# com a voz do Windows (SAPI). Sem rede, sem chave.
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [string]$ArgStr = ''
)

$ErrorActionPreference = 'Stop'
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch {}

Add-Type -AssemblyName System.Speech
$synth = New-Object System.Speech.Synthesis.SpeechSynthesizer
# Voz portuguesa se existir; senao a predefinida.
$pt = $synth.GetInstalledVoices() | Where-Object { $_.VoiceInfo.Culture.Name -like 'pt*' } | Select-Object -First 1
if ($pt) { $synth.SelectVoice($pt.VoiceInfo.Name) }

$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $Exe
$psi.Arguments = $ArgStr
$psi.UseShellExecute = $false
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true
$psi.CreateNoWindow = $true
$psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
$psi.WorkingDirectory = Split-Path -Parent $Exe

$p = [System.Diagnostics.Process]::Start($psi)
$errTask = $p.StandardError.ReadToEndAsync()

while (-not $p.StandardOutput.EndOfStream) {
    $line = $p.StandardOutput.ReadLine()
    [Console]::Out.WriteLine($line)
    if ($line -match 'say: "(.*)"') {
        $texto = $Matches[1]
        if ($texto -and $texto.Trim().Length -gt 0) {
            try {
                # Uma fala de cada vez: cancela a anterior e espera que esta acabe,
                # para o texto nao se atropelar quando o modelo diz varias seguidas.
                $synth.SpeakAsyncCancelAll()
                $prompt = $synth.SpeakAsync($texto)
                $espera = [Diagnostics.Stopwatch]::StartNew()
                while ($prompt -and -not $prompt.IsCompleted -and $espera.ElapsedMilliseconds -lt 15000) {
                    Start-Sleep -Milliseconds 50
                }
            } catch {}
        }
    }
}
$p.WaitForExit()
$err = $errTask.Result
if ($err) { [Console]::Error.Write($err) }
try { $synth.SpeakAsyncCancelAll(); $synth.Dispose() } catch {}
exit $p.ExitCode
