@echo off
rem Freefall - modo voz continuo. Esc duas vezes seguidas para tudo.
rem As respostas do modelo (linhas say: "...") sao lidas em voz alta pela voz do Windows.
setlocal
for /f "tokens=2,*" %%A in ('reg query "HKCU\Environment" /v GEMINI_API_KEY ^| findstr /i GEMINI_API_KEY') do set "GEMINI_API_KEY=%%B"
cd /d C:\g\freefall-audit\freefall
start "" /min powershell -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "C:\g\freefall-audit\freefall\voz.ps1" -Exe "C:\g\freefall-audit\freefall\.venv\Scripts\freefall.exe" -ArgStr "run --live --yes-live --no-confirm --stt gemini --provider gemini:gemini-3.1-flash-lite --decider gemini-decision --voice"
