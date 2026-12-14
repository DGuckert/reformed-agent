# Saved chats in Reformed Agent Desktop

Open **Chats** to find a conversation in the current profile. The list includes
saved desktop, CLI and TUI chats. These controls need a desktop and gateway
built from this revision.

## Find and continue a chat

1. Enter part of a title, the first message preview, a project name, a chat
   ID or a source in **Search**. Select **Find** or press Enter. Search
   includes chats beyond the first page.
2. Select **Open** beside a result. Wait for the current turn to finish and
   send or clear any draft before switching.
3. Send your next message to continue that chat, or select **Chats** then
   **New chat** to start again.

If the gateway only supports the older chat list, search filters the loaded
page. Select **Load more chats** to include older conversations.

## Find a phrase in a saved message

Enter a phrase and select **Find including messages**. This also searches
saved user messages and assistant replies in the selected view and project.
Punctuation such as `%` and `_` matches literally. Chats found this way show
**Match in a saved message**. The list keeps the original preview.

Select **Search older chats** to continue, even if the first group has no
matches. If a chat is too large to search in one pass, the list warns that
some messages could not be searched.

Open a chat marked **Match in a saved message** and select **Show match**
to read a short extract. The extract comes from the chat as it is when you
open it: the most recent saved message that contains the search text, which
is another message if the chat has changed since the search. This works
even when the message is older than the 200 shown in the chat. The chat
already open shows **Current chat** in place of **Open**, so start from
another chat or select **New chat** first.

The extract is unavailable if no saved message contains the search text
any longer, the match is longer than 512 bytes or the chat is too large to
search in one pass. **Hide match** closes the extract. Opening another screen, sending a
message, reconnecting or new activity in the chat removes **Show match**.
To get it back, start from another chat and search again.

Select **Find** to return to the usual search or **Clear** to remove the
query. Older gateways may omit **Find including messages**.

## Pin or archive a chat

Select **Pin** to add a chat to **Pinned**. It stays in **Active** too.
**Unpin** removes it from **Pinned**. Each view shows the newest chats first.
Search and project filters apply within the selected view.

Select **Archive** to move a chat out of both lists. Open **Archived** to
read it or select **Restore** to return it to **Active**. Restoring a pinned
chat also returns it to **Pinned**. A branch starts active and unpinned.

These controls organise the desktop list only. Archiving keeps the messages
and project, leaves the current chat open and does not stop a running turn.
Other clients can still find the chat. If another window changes the list,
select **Refresh** and check the current state before trying again.

Older gateways may show a single list without these controls.

## Stop a reply

Whilst the reply to your message is streaming, select **Stop** beside
**Send** or press Esc. If a list or menu is open, Esc closes it
instead. The reply so far stays in the chat with a **Stopped**
note, your draft is kept and you can send the next message straight away.

Stop ends the turn the chat is running. If another window is using the same
chat, Stop can end its turn. Stop does not undo a command that has already
run. If the stop fails, the reply carries on and the window says why. Select
**Stop** again to retry.

## Copy and paste

Select **Copy** at the right of a message to put its text on the clipboard.
With the keyboard, press Tab until **Copy** beside the message is highlighted,
then press Enter or Space. The button reads **Copied** for a moment.

Copy takes the message text only, without the 'You:' or 'Assistant:' label.
Invisible control characters are left out. Line breaks and tabs are kept. A
reply that is still arriving cannot be copied until it finishes or you stop it.

You cannot copy part of a message by selecting it. Each message you can copy
adds a stop when you move through the window with Tab.

You can paste text from other programs into the **Message** box and the other
fields. Invisible control characters are left out here too. More than 512 KB
of pasted text at once is refused: a paste that would pass the limit is left
out whole, and a short notice says so. Pasting never sends
the message, even when the text ends in a line break. Only text is pasted:
pasting an image changes nothing. Spaces and line breaks are removed from a
pasted API key.

## See what tools a reply used

When a turn uses tools, such as running a command, reading a file or searching
the web, a **Tool calls** line appears under its reply. The line gives the
number of calls, how many are still running whilst the reply arrives, and how
many failed. Select the line to open the list, and select it again to close
it. With the keyboard, press Tab until the line is highlighted, then press
Enter or Space.

The list shows each call in the order it started: the tool's name and what it
was given, such as a command or a file name, with its result underneath.

- **Running**: the tool has not finished yet.
- **Done**: the tool finished, whether or not it succeeded. A summary of its
  result follows when there is one.
- **Failed**: the turn ended before the tool finished. The reason follows.
- **No result reported**: the reply finished without a result for this call.

Each summary is one shortened line. The gateway masks secret values it knows
before it sends the summary. Copy on the reply takes the reply text only, not
the list.

The list covers only what this window received whilst it was open: a saved
chat you reopen shows no earlier tool calls. A reply lists at most its first
100 calls. The list does not show a tool's full output.

## Try another answer from an earlier reply

Select **Branch** beside the original chat. Choose **Branch at reply** under
the answer you want to keep. The new chat includes that reply and the history
up to it. Later turns stay in the original. Opening the branch sends no prompt
and runs no tools. Each chat keeps its own later turns.

If the window loses the confirmation, select **Retry branch** in the same
window. It checks for the saved copy first, even if you have since continued
the original. After closing the window, check **Chats** for an existing
branch before making another copy.

## Group chats by project

Select **Project** beside a chat, enter a name or choose an existing project,
then select **Save project**. Use the project filter to see its chats. Choose
**Unassigned** to see chats without a project.

A branch starts in the original chat's project. Moving either chat later
leaves the other where it was. **Remove from project** keeps the chat. The
project disappears from the list when its last chat leaves.

Projects are labels within the profile. Changing a label leaves the working
folder, tool settings and file access unchanged.
