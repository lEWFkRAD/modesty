# One Main chat for several computers

Every Modesty has a Main chat. When you use Modesty on more than one computer, you can let them all
show the same Main. It lives on one computer, its home. The others pass on what belongs to it.

On each of the other computers, add this to `config.toml` and restart the gateway:

```toml
[main_home]
name = "Onyx"                       # what the apps call it when it does not answer
url = "http://127.0.0.1:8791"       # its gateway
token_file = "~/.modesty/keys/onyx_gateway_token"
this_computer = "the laptop (run commands there with: ssh laptop)"
```

- `url` must be an `https` address or an address on the same computer, for example the local end of
  an SSH tunnel. With any other address the setting is ignored, because the token would be readable
  on the way.
- `token_file` holds the gateway token of the home. Keep it readable only for you (`chmod 600`).
- `this_computer` is told to Main with each message you write there. Say how Main reaches the files
  and commands of that computer. Its tools run at home.

What changes on those computers:

- The apps open the Main of the home. Messages, files, questions, background commands and subagents
  of Main work as before.
- Model, thinking level and scope of Main are those of the home.
- The Main chat they had before stays in the list as "Main, on this computer only". Nothing is
  copied or moved.
- All other chats stay on their own computer.
- When the home does not answer, the apps say so. A message for Main is refused, never stored in
  another chat.
- The Work Wall and the list of approvals show only what is on the computer itself. A question or an
  approval in the Main chat can be answered there.

The home needs no setting. Install the same version on all computers.
