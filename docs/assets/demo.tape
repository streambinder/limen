# Demo env: in ~/limen put models.json with only the limen
# provider (baseUrl http://localhost:8001/v1, api
# openai-completions, apiKey "$LIMEN_API_KEY") and one static
# model, id limen/<fresh-uuid>, name limen, contextWindow
# 1000000, maxTokens 16384; and settings.json with that id as
# defaultModel and defaultProvider, quietStartup true, and
# extensions ["-builtin:mcp"]. Fresh UUID per take, or the
# Muse remembers the previous one.

Output demo.gif

Set Shell "bash"
Set FontSize 18
Set Columns 80
Set Rows 24
Set WindowBar Colorful
Set BorderRadius 10

Env PI_CODING_AGENT_DIR "~/limen"

Hide
Type `clear`
Enter
Show

Type `pi`
Sleep 500ms
Enter
Wait+Screen@30s /\(limen\) limen/
Sleep 2s

Type `/model`
Sleep 500ms
Enter
Sleep 2s

Enter
Sleep 1s

Type `What is 17 times 23? Reply with the number only.`
Sleep 500ms
Enter
Wait+Screen@30s /391/
Sleep 2s

Type `Write ten lines of lorem ipsum to /tmp/limen-demo.txt. Then read the file back. Then run the line-count command on it. Reply with the line count only.`
Sleep 500ms
Enter
Wait+Screen@90s /wc/
Enter
Wait+Screen@30s /10 /
Sleep 20s
Sleep 2s
