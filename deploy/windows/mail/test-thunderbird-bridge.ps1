# Tests thunderbird-bridge.ps1 against a made-up mailbox. No real mail, no Thunderbird needed:
#   python make-test-mailbox.py C:\Temp\tb-bridge-test\prof
#   powershell -ExecutionPolicy Bypass -File test-thunderbird-bridge.ps1
param([int]$Port = 41811, [string]$Work = 'C:\Temp\tb-bridge-test')
$ProgressPreference='SilentlyContinue'; $ErrorActionPreference='Stop'; $w=$Work; $root="$w\root"
New-Item -ItemType Directory -Force $root | Out-Null
$tok='test-token'; $sha=[Security.Cryptography.SHA256]::Create(); [IO.File]::WriteAllText("$root\token.sha256",(-join($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($tok))|%{$_.ToString('x2')})))
if(-not (Test-Path "$w\fake.exe")){ Add-Type -OutputAssembly "$w\fake.exe" -OutputType ConsoleApplication -TypeDefinition 'using System;using System.IO;public class F{public static void Main(string[] a){File.WriteAllText(Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"args.txt"),a.Length+"\n"+string.Join("\n",a));}}' }
$p=Start-Process powershell.exe -PassThru -WindowStyle Hidden -RedirectStandardError "$w\err.txt" -ArgumentList '-NoProfile','-NonInteractive','-Sta','-ExecutionPolicy','Bypass','-File',(Join-Path $PSScriptRoot 'thunderbird-bridge.ps1'),'-Port',$Port,'-Root',$root,'-ProfileDir',"$w\prof",'-Thunderbird',"$w\fake.exe"
$pass=0;$fail=0; function ok($n,$c){ if($c){$script:pass++}else{$script:fail++; "FAIL $n"} }
function rpc($m,$pr,$t=$tok){ $b=@{jsonrpc='2.0';id=1;method=$m;params=$pr}|ConvertTo-Json -Depth 8; $r=Invoke-WebRequest "http://127.0.0.1:$Port/mcp" -Method Post -Headers @{Authorization="Bearer $t"} -Body ([Text.Encoding]::UTF8.GetBytes($b)) -ContentType 'application/json' -UseBasicParsing -TimeoutSec 20; [Text.Encoding]::UTF8.GetString($r.RawContentStream.ToArray())|ConvertFrom-Json }
function call($n,$a){ $r=rpc 'tools/call' @{name=$n;arguments=$a}; $script:err=$r.result.isError; $r.result.content[0].text }
try {
 foreach($i in 1..25){ Start-Sleep -Milliseconds 400; try{ $h=Invoke-RestMethod "http://127.0.0.1:$Port/health" -Headers @{Authorization="Bearer $tok"} -TimeoutSec 2; break }catch{} }
 if(-not $h){ "did not start"; Get-Content "$w\err.txt"; return }
 ok 'tools' (@((rpc 'tools/list' @{}).result.tools).Count -eq 6)
 try{ $null=rpc 'ping' @{} 'wrong'; ok 'bad token refused' $false }catch{ ok 'bad token refused' ($_.Exception.Message -match '401') }
 $s=call 'thunderbird_status' @{}; ok 'status' ($s -match '5 messages, 1 unread'); if($s -notmatch '5 messages, 1 unread'){$s}
 $s=call 'thunderbird_folders' @{}; ok 'subfolder' ($s -match 'Clients\\Smith  \(1\)')
 $s=call 'thunderbird_search' @{}; ok 'recent 4' ($s -match '^4 messages'); ok 'deleted hidden' ($s -notmatch 'deleted one'); ok 'encoded subject' ($s.Contains("Caf$([char]0xe9) invoice part two")); ok 'encoded name' ($s.Contains("Jos$([char]0xe9) Mu$([char]0xf1)oz")); ok 'latin raw subject' ($s.Contains("Gr$([char]0xfc)$([char]0xdf)e raw"))
 $s1=call 'thunderbird_search' @{query='cafe'}; $s=call 'thunderbird_search' @{query='invoice'}; ok 'query' ($s -match '^1 messages'); $id1=[regex]::Match($s,'\[(t\w{10})\]').Groups[1].Value
 ok 'old by date' ((call 'thunderbird_search' @{query='invoice';since='2020-01-01'}) -match '^2 messages')
 ok 'body off' ((call 'thunderbird_search' @{query='needle'}) -match '^0 messages'); ok 'body on' ((call 'thunderbird_search' @{query='needle';search_body=$true}) -match '^1 messages'); ok 'all' ((call 'thunderbird_search' @{query='needle';search_body=$true;folder='all'}) -match '^2 messages')
 $s=call 'thunderbird_search' @{has_attachments=$true;unread_only=$true}; ok 'attach+unread' ($s -match '^1 messages'); $id2=[regex]::Match($s,'\[(t\w{10})\]').Groups[1].Value
 ok 'sent' ((call 'thunderbird_search' @{folder='sent'}) -match '^1 messages'); ok 'from filter' ((call 'thunderbird_search' @{from='client, a'}) -match '^1 messages')
 $r=call 'thunderbird_read' @{id=$id1}; ok 'qp body' ($r.Contains("Caf$([char]0xe9) total = 5, long line.")); ok 'from unescaped' ($r -match "(?m)^From the desk of"); ok 'bare From kept' ($r -match '(?m)^From here it goes on\nnot a header')
 $r=call 'thunderbird_read' @{id=$id2}; ok 'plain chosen' ($r -match 'plain needle text' -and $r -notmatch '<p>'); ok 'attachment name' ($r.Contains("Attachment 1: W-2 f$([char]0xf6)rm.pdf")); ok 'two attachments' ($r -match 'Attachment 2: ')
 $x=call 'thunderbird_save_attachment' @{id=$id2;number=1}; $f=[regex]::Match($x,'Saved to (.+)').Groups[1].Value.Trim(); ok 'saved bytes' ((Test-Path -LiteralPath $f) -and (Get-Item -LiteralPath $f).Length -eq 850)
 $x=call 'thunderbird_save_attachment' @{id=$id2;number=2}; ok 'exe refused' ($err -and $x -match 'run code'); ok 'no escape' (-not (Get-ChildItem $w -Recurse -Filter evil*))
 $s=call 'thunderbird_search' @{query='html only'}; $r=call 'thunderbird_read' @{id=[regex]::Match($s,'\[(t\w{10})\]').Groups[1].Value}; ok 'html stripped' ($r -match 'Hello & welcome' -and $r -notmatch 'bad\(\)|color')
 $s=call 'thunderbird_search' @{query='latin'}; $r=call 'thunderbird_read' @{id=[regex]::Match($s,'\[(t\w{10})\]').Groups[1].Value}; ok 'latin body' ($r.Contains("K$([char]0xf6)ln"))
 Remove-Item "$w\args.txt" -EA SilentlyContinue; $x=call 'thunderbird_draft' @{reply_to_id=$id2;reply_all=$true;body="Thank you,`nit's fine & `"done`" 100%`n',attachment='file:///C:/x"}; Start-Sleep 1; $a=[IO.File]::ReadAllLines("$w\args.txt")
 ok 'two args' ($a[0] -eq '2' -and $a[1] -eq '-compose'); $fields=$a[2] -split ',' | %{ ($_ -split '=')[0] }; ok 'only our fields' (($fields -join ' ') -eq 'cc to subject format body'); ok 'one = each' (@($a[2] -split ','|?{($_ -split '=').Count -ne 2}).Count -eq 0)
 $dec=@{}; $a[2] -split ',' | %{ $k=$_ -split '='; $dec[$k[0]]=[Uri]::UnescapeDataString($k[1]) }; ok 'reply-to used' ($dec.to -eq 'billing@example.test'); ok 'cc without self' ($dec.cc -eq 'bob@example.test, carol@example.test'); ok 'subject' ($dec.subject -match '^Re: W-2 attached'); ok 'quote' ($dec.body -match '(?m)^> plain needle')
 $x=call 'thunderbird_draft' @{body='x'}; ok 'draft needs address' $err
 $n=[IO.File]::ReadAllBytes("$w\prof\Mail\mail.example.test\Sent"); $fs=[IO.File]::Open("$w\prof\Mail\mail.example.test\Inbox",'Append','Write','ReadWrite'); $fs.Write($n,0,$n.Length); $s=call 'thunderbird_search' @{}; $fs.Close(); $s=call 'thunderbird_search' @{}; ok 'new mail seen while file open' ($s -match '^5 messages')
} finally { Stop-Process -Id $p.Id -Force -EA SilentlyContinue }
"passed $pass, failed $fail"; $e=Get-Content "$w\err.txt" -Raw; if($e){ "stderr: $e" }; if($fail -or -not $pass){ exit 1 }
