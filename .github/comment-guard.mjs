// Hides a comment that tells people to run a command that downloads code and runs it at once
// (`irm ... | iex` and the like). Bots post these as "fixes" under new issues within a minute, and
// people have been infected by them. Run by .github/workflows/comment-guard.yml.
//
// Made to miss rather than to hide a real comment:
// - only comments of people with no role in the repository, under somebody else's issue, pull
//   request or discussion (the bots never opened the issue they answer);
// - only a whole command that downloads and runs; naming `iex` or `irm`, or downloading to a file,
//   is fine, and so are quoted lines and Scoop's own install command;
// - the comment is only folded, which one click undoes. Nothing is deleted and nobody is blocked.

import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const GET = String.raw`(?:irm|iwr|curl|wget|invoke-restmethod|invoke-webrequest|start-bitstransfer)(?:\.exe)?\b|\.?download(?:string|data)(?:async)?\b`;
const RUN = String.raw`(?:iex|invoke-expression)\b`;

/** One line that downloads and runs. */
const LINE = [
  // irm https://... | iex
  new RegExp(String.raw`(?:^|[^\w-])(?:${GET})[^\n]*\|\s*(?:&\s*)?["'(]*${RUN}`),
  // iex (irm ...), iex "$(irm ...)", iex ((New-Object Net.WebClient).DownloadString(...))
  new RegExp(String.raw`(?:^|[^\w-])${RUN}\s*(?:-command\s+)?(?=["'&$(@])[^\n]*?[^\w-](?:${GET})`),
  // & ([scriptblock]::Create((irm ...)))
  new RegExp(String.raw`scriptblock\]\s*::\s*create\s*\([^\n]*(?:${GET})`),
  // mshta https://...
  /(?:^|[^\w-])mshta(?:\.exe)?\s+["']?(?:https?:|javascript:|vbscript:|\\\\)/,
  // powershell -enc <base64>
  /(?:^|[^\w-])(?:powershell|pwsh)(?:\.exe)?\s[^\n]*-e(?:c|nc|ncodedcommand)?\s+["']?[a-z0-9+/=]{40,}/,
];

/** The same over several lines of one code block: `$a = irm ...`, then `iex $a`. */
const BLOCK_GET = new RegExp(String.raw`(?:^|[=(;|&{]|&&)\s*(?:${GET})\s*[("'$\w-]|\.downloadstring\s*\(`, 'm');
const BLOCK_RUN = new RegExp(String.raw`(?:^|[;|&{])\s*${RUN}\s*["'$(&]`, 'm');

/** `irm get.scoop.sh | iex`, the install command on scoop.sh, alone on its line. */
const SCOOP = /^[\s>$]*(?:ps>\s*)?(?:irm|iwr|invoke-restmethod|invoke-webrequest)(?:\s+-(?:uri|usebasicparsing|useb))*\s+["']?(?:https:\/\/)?get\.scoop\.sh\/?["']?\s*\|\s*(?:iex|invoke-expression)\s*$/;

/** The text as PowerShell reads it: case, look-alike and invisible characters, `` i`ex `` and `i^ex`. */
function plain(text) {
  return text
    .normalize('NFKC')
    .replace(/[­​-‏⁠-⁤﻿]/g, '')
    .replace(/[`^]/g, '')
    .toLowerCase();
}

/** Whether `body` holds a command that downloads code and runs it. */
export function isDownloadAndRun(body) {
  const blocks = [];
  let block = null;
  const lines = [];
  for (const raw of (body ?? '').split(/\r?\n/)) {
    if (/^\s*>/.test(raw)) continue; // quoted from somebody else
    if (/^\s*(?:```|~~~)/.test(raw) && !/^\s*```[^`]+```/.test(raw)) {
      if (block) {
        blocks.push(block.join('\n'));
        block = null;
      } else {
        block = [];
      }
      continue;
    }
    const line = plain(raw);
    if (SCOOP.test(line)) continue;
    lines.push(line);
    block?.push(line);
  }
  if (block) blocks.push(block.join('\n'));
  return (
    lines.some((line) => LINE.some((rule) => rule.test(line))) ||
    blocks.some((text) => BLOCK_GET.test(text) && BLOCK_RUN.test(text))
  );
}

/** Whether the comment of a webhook event is one to look at: not from the repository's own people
 * or a bot GitHub knows, and not under the writer's own issue or discussion. */
export function isFromStranger(event) {
  const { comment } = event;
  const thread = event.issue ?? event.discussion;
  return (
    comment.user?.type !== 'Bot' &&
    !['OWNER', 'MEMBER', 'COLLABORATOR', 'CONTRIBUTOR'].includes(comment.author_association) &&
    comment.user?.login !== thread.user?.login
  );
}

export const WARNING = `⚠️ A comment here was hidden automatically: it tells you to run a command that downloads code and runs it, which is how malware gets spread. **Don't run it.** If you did, disconnect that PC, scan it, and change your passwords from another device. If this was a mistake, the maintainer will show the comment again.

这里有一条留言被自动隐藏了：它让你运行一条会从网上下载并直接执行代码的命令，恶意程序常用这种方式传播。**请不要运行**。如果运行过，请先断网并全盘扫描，再用另一台设备修改密码。如果是误判，维护者会恢复显示。`;

async function graphql(query, variables) {
  const response = await fetch('https://api.github.com/graphql', {
    method: 'POST',
    headers: { authorization: `bearer ${process.env.GH_TOKEN}`, 'content-type': 'application/json' },
    body: JSON.stringify({ query, variables }),
  });
  const { data, errors } = await response.json();
  if (!response.ok || errors) throw new Error(`GitHub answered ${response.status}: ${JSON.stringify(errors)}`);
  return data;
}

async function main() {
  const event = JSON.parse(readFileSync(process.env.GITHUB_EVENT_PATH, 'utf8'));
  if (!isFromStranger(event) || !isDownloadAndRun(event.comment.body)) {
    console.log('nothing to hide');
    return;
  }
  const id = event.comment.node_id;
  const { node } = await graphql('query($id:ID!){node(id:$id){... on Minimizable{isMinimized}}}', { id });
  if (!node || node.isMinimized) {
    console.log('already gone or hidden');
    return;
  }
  await graphql('mutation($id:ID!){minimizeComment(input:{subjectId:$id,classifier:SPAM}){clientMutationId}}', { id });
  console.log(`hid ${event.comment.html_url}`);
  if (event.discussion) {
    await graphql('mutation($on:ID!,$body:String!){addDiscussionComment(input:{discussionId:$on,body:$body}){clientMutationId}}', {
      on: event.discussion.node_id,
      body: WARNING,
    });
  } else {
    await graphql('mutation($on:ID!,$body:String!){addComment(input:{subjectId:$on,body:$body}){clientMutationId}}', {
      on: event.issue.node_id,
      body: WARNING,
    });
  }
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) await main();
