use clap::{
    App as Argparse, AppSettings as ArgParseSettings, Arg, ArgMatches,
    SubCommand,
};
use matrix_sdk::ruma::EventId;
use url::Url;

use weechat::{
    buffer::Buffer,
    hooks::{Command, CommandCallback, CommandSettings},
    Args, Prefix, Weechat,
};

use super::{
    event_selector::{select_event, thread_root_of_copy},
    join::{print_no_join_server_error, JoinCommand},
    parse_and_run,
    verification::VerificationCommand,
};
use crate::{
    commands::{DevicesCommand, KeysCommand, MediaCommand, VerifyCommand},
    config::ConfigHandle,
    room::{HistoryPageResult, ThreadFilter},
    MatrixServer, Servers, PLUGIN_NAME,
};

pub struct MatrixCommand {
    servers: Servers,
    config: ConfigHandle,
}

/// Validate the `<index>` argument of `/matrix threads open`.
fn parse_thread_index(value: String) -> Result<(), String> {
    match value.parse::<usize>() {
        Ok(index) if index > 0 => Ok(()),
        _ => Err("index must be a positive number".to_owned()),
    }
}

impl MatrixCommand {
    pub fn create(
        servers: &Servers,
        config: &ConfigHandle,
    ) -> Result<Command, ()> {
        let matrix_settings = CommandSettings::new("matrix")
            .description("Matrix chat protocol command.")
            .add_argument("server add <server-name> <hostname>[:<port>]")
            .add_argument("server delete|list|listfull <server-name>")
            .add_argument("connect <server-name>")
            .add_argument("join <room-id-or-alias>")
            .add_argument("devices delete|list|set-name")
            .add_argument("keys import|export <file> <passphrase>")
            .add_argument("media download <mxc-uri> [file]")
            .add_argument("verify <contact> <device-id>")
            .add_argument("verification info [contact]")
            .add_argument("disconnect <server-name>")
            .add_argument("reconnect <server-name>")
            .add_argument("sso-complete <server-name> <login-token>")
            .add_argument("history")
            .add_argument("read")
            .add_argument("thread <event-id|$id|index|/pattern/>")
            .add_argument("threads list [all|participated]|more|open <index>")
            .add_argument("cursor reply|thread|id|link <tags>")
            .add_argument("version")
            .add_argument("help <matrix-command> [<matrix-subcommand>]")
            .arguments_description(format!(
                "      server: List, add, or remove Matrix servers.
     connect: Connect to Matrix servers.
  disconnect: Disconnect from one or all Matrix servers.
   reconnect: Reconnect to server(s).
        join: Join a Matrix room by ID or alias.
sso-complete: Finish SSO login with a copied loginToken.
     history: Load an older page of messages in the current room.
        read: Mark the current room as read.
      thread: Open a thread buffer on an event and load its complete \
              history. Pick the event by ID, by index (1 = latest, 4 = four \
              back) or by /pattern/.
     threads: List the threads of the current room.
      cursor: Act on the message under the cursor, for cursor-mode keys: \
              reply puts /reply <event> in the input, thread opens its \
              thread, id and link insert its event ID or matrix.to link. \
              <tags> is ${{_chat_line_tags}} in the key binding.
     version: Show version information about weechat-matrix.
     devices: {}
        keys: {}
       media: {}
      verify: {}
verification: {}
        help: Show detailed command help.\n
Use /matrix [command] help to find out more.\n",
                DevicesCommand::DESCRIPTION,
                KeysCommand::DESCRIPTION,
                MediaCommand::DESCRIPTION,
                VerifyCommand::DESCRIPTION,
                VerificationCommand::DESCRIPTION,
            ))
            .add_completion("server add|delete|list|listfull")
            .add_completion("devices list|delete|set-name %(matrix-users)")
            .add_completion(format!("keys {}", KeysCommand::COMPLETION))
            .add_completion(format!("media {}", MediaCommand::COMPLETION))
            .add_completion("verify %(matrix-users)")
            .add_completion(format!(
                "verification {}",
                VerificationCommand::COMPLETION
            ))
            .add_completion("connect %(matrix_servers)")
            .add_completion("disconnect %(matrix_servers)")
            .add_completion("reconnect %(matrix_servers)")
            .add_completion("sso-complete %(matrix_servers)")
            .add_completion("thread")
            .add_completion("threads list|more|open")
            .add_completion(
                "help server|connect|disconnect|reconnect|join|sso-complete|history|read|thread|threads|version|keys|devices|media|verify|verification",
            );

        Command::new(
            matrix_settings,
            MatrixCommand {
                servers: servers.clone(),
                config: config.clone(),
            },
        )
    }

    fn add_server(&self, args: &ArgMatches) {
        let server_name = args
            .value_of("name")
            .expect("Server name not set but was required");
        let homeserver = args
            .value_of("homeserver")
            .expect("Homeserver not set but was required");
        let homeserver = Url::parse(homeserver)
            .expect("Can't parse Homeserver even if validation passed");

        let mut config_borrow = self.config.borrow_mut();
        let mut section = config_borrow
            .search_section_mut("server")
            .expect("Can't get server section");

        let server = MatrixServer::new(
            server_name,
            &self.config,
            &mut section,
            self.servers.clone(),
        );

        self.servers.insert(server);

        let homeserver_option = section
            .search_option(&format!("{}.homeserver", server_name))
            .expect("Homeserver option wasn't created");
        homeserver_option.set(homeserver.as_str(), true);

        Weechat::print(&format!(
            "{}: Server {}{}{} has been added.",
            PLUGIN_NAME,
            Weechat::color("chat_server"),
            server_name,
            Weechat::color("reset")
        ));
    }

    fn delete_server(&self, args: &ArgMatches) {
        let server_name = args
            .value_of("name")
            .expect("Server name not set but was required");

        let connected = {
            if let Some(s) = self.servers.get(server_name) {
                s.connected()
            } else {
                Weechat::print(&format!(
                    "{}: No such server {}{}{} found.",
                    PLUGIN_NAME,
                    Weechat::color("chat_server"),
                    server_name,
                    Weechat::color("reset")
                ));
                return;
            }
        };

        if connected {
            Weechat::print(&format!(
                "{}: Server {}{}{} is still connected.",
                PLUGIN_NAME,
                Weechat::color("chat_server"),
                server_name,
                Weechat::color("reset")
            ));
            return;
        }

        let server = self.servers.remove(server_name).unwrap();

        drop(server);

        Weechat::print(&format!(
            "{}: Server {}{}{} has been deleted.",
            PLUGIN_NAME,
            Weechat::color("chat_server"),
            server_name,
            Weechat::color("reset")
        ));
    }

    fn list_servers(&self, details: bool) {
        if self.servers.borrow().is_empty() {
            return;
        }

        Weechat::print("\nAll Matrix servers:");

        // TODO print out some stats if the server is connected.
        for server in self.servers.borrow().values() {
            Weechat::print(&format!("    {}", server.get_info_str(details)));
        }
    }

    fn server_command(&self, args: &ArgMatches) {
        match args.subcommand() {
            ("add", Some(subargs)) => self.add_server(subargs),
            ("delete", Some(subargs)) => self.delete_server(subargs),
            ("list", _) => self.list_servers(false),
            ("listfull", _) => self.list_servers(true),
            _ => self.list_servers(false),
        }
    }

    fn server_not_found(&self, server_name: &str) {
        Weechat::print(&format!(
            "{}{}: Server \"{}{}{}\" not found.",
            Weechat::prefix(Prefix::Error),
            PLUGIN_NAME,
            Weechat::color("chat_server"),
            server_name,
            Weechat::color("reset")
        ));
    }

    fn connect_command(&self, args: &ArgMatches) {
        let server_names = args
            .values_of("name")
            .expect("Server names not set but were required");

        for server_name in server_names {
            if let Some(s) = self.servers.get(server_name) {
                match s.connect() {
                    Ok(_) => (),
                    Err(e) => Weechat::print(&format!("{:?}", e)),
                }
            } else {
                self.server_not_found(server_name)
            }
        }
    }

    fn disconnect_command(&self, args: &ArgMatches) {
        let server_name = args
            .value_of("name")
            .expect("Server name not set but was required");

        if let Some(s) = self.servers.get(server_name) {
            s.disconnect();
        } else {
            self.server_not_found(server_name)
        }
    }

    fn sso_complete_command(&self, args: &ArgMatches) {
        let server_name = args
            .value_of("name")
            .expect("Server name not set but was required");
        let login_token = args
            .value_of("login-token")
            .expect("Login token not set but was required")
            .to_owned();

        if let Some(s) = self.servers.get(server_name) {
            s.complete_sso_login(login_token);
        } else {
            self.server_not_found(server_name)
        }
    }

    fn join_command(&self, buffer: &Buffer, args: &ArgMatches) {
        let room_id_or_alias = args
            .value_of("room")
            .expect("Room not set but was required")
            .to_owned();

        if !JoinCommand::join_room(
            &self.servers,
            buffer,
            room_id_or_alias,
            true,
        ) {
            print_no_join_server_error();
        }
    }

    /// `/matrix cursor <action> <tags>`, run by the cursor-mode keys with
    /// the tags of the line under the cursor.
    fn cursor_command(&self, buffer: &Buffer, args: &ArgMatches) {
        let Some(room) = self.servers.find_room(buffer) else {
            return;
        };
        let tags = args
            .values_of("tags")
            .map(|words| words.collect::<Vec<_>>().join(" "))
            .unwrap_or_default();
        let tags = tags.as_str();
        let Some(event_id) = tags
            .split(',')
            .find_map(|tag| tag.strip_prefix("matrix_id_"))
            .and_then(|id| EventId::parse(id).ok())
        else {
            Weechat::print(&format!(
                "{}{}: No Matrix message under the cursor.",
                Weechat::prefix(Prefix::Error),
                PLUGIN_NAME,
            ));
            return;
        };
        let insert = |text: &str| {
            buffer.set_input(text);
            buffer.set_input_position(text.chars().count() as i32);
        };

        match args.value_of("action") {
            Some("reply") => insert(&format!("/reply {event_id} ")),
            Some("id") => insert(&format!("{}{event_id} ", buffer.input())),
            Some("link") => insert(&format!(
                "{}https://matrix.to/#/{}/{event_id} ",
                buffer.input(),
                room.room_id()
            )),
            Some("thread") => {
                // A thread reply shown in the room opens its own thread,
                // even when its root is older than the loaded history.
                let copied_root = tags
                    .split(',')
                    .find_map(|tag| tag.strip_prefix("matrix_thread_copy_"))
                    .and_then(|root| EventId::parse(root).ok());
                let handle = match &copied_root {
                    Some(root) => room.open_known_thread_buffer(root),
                    None => room.open_thread_buffer(&event_id),
                };
                let opened = handle.is_some_and(|handle| {
                    handle
                        .upgrade()
                        .map(|thread_buffer| thread_buffer.switch_to())
                        .is_ok()
                });
                match opened {
                    true => {}
                    false => Weechat::print(&format!(
                        "{}{}: Can't open the thread of {}.",
                        Weechat::prefix(Prefix::Error),
                        PLUGIN_NAME,
                        copied_root.as_deref().unwrap_or(&event_id),
                    )),
                }
            }
            _ => {}
        }
    }

    fn thread_command(&self, buffer: &Buffer, args: &ArgMatches) {
        let Some(room) = self.servers.find_room(buffer) else {
            Weechat::print(&format!(
                "{}{}: Run /matrix thread from a Matrix room buffer.",
                Weechat::prefix(Prefix::Error),
                PLUGIN_NAME,
            ));
            return;
        };
        // A /pattern/ may contain spaces, which the parser split into words.
        let argument = args
            .values_of("event")
            .expect("Event not set but was required")
            .collect::<Vec<_>>()
            .join(" ");
        // `$ID`, the short ID shown in `[ Thread: ID … ]`, names a thread.
        let short_root = argument
            .strip_prefix('$')
            .filter(|id| !id.contains(':') && id.len() < 20)
            .and_then(|id| room.thread_root_for_short_id(id));
        let selected = match short_root {
            Some(root) => Ok(root),
            None => select_event(buffer, &argument),
        };
        let event_id = match selected {
            // A thread reply shown in the room opens its own thread.
            Ok(event_id) => thread_root_of_copy(buffer, &event_id)
                .unwrap_or(event_id),
            Err(error) => {
                Weechat::print(&format!(
                    "{}{}: {}",
                    Weechat::prefix(Prefix::Error),
                    PLUGIN_NAME,
                    error,
                ));
                return;
            }
        };

        if let Some(handle) = room.open_thread_buffer(&event_id) {
            if let Ok(thread_buffer) = handle.upgrade() {
                thread_buffer.switch_to();
            }
        } else {
            Weechat::print(&format!(
                "{}{}: Event {} is not loaded in this room.",
                Weechat::prefix(Prefix::Error),
                PLUGIN_NAME,
                event_id,
            ));
        }
    }

    fn threads_command(&self, buffer: &Buffer, args: &ArgMatches) {
        let Some(room) = self.servers.find_room(buffer) else {
            Weechat::print(&format!(
                "{}{}: Run /matrix threads from a Matrix room buffer.",
                Weechat::prefix(Prefix::Error),
                PLUGIN_NAME,
            ));
            return;
        };

        match args.subcommand() {
            ("list", subargs) => {
                let filter = ThreadFilter::from_arg(
                    subargs.and_then(|args| args.value_of("include")),
                );
                Weechat::spawn(async move {
                    room.list_threads(filter).await
                })
                .detach();
            }
            ("more", _) => {
                Weechat::spawn(async move { room.more_threads().await })
                    .detach();
            }
            ("open", subargs) => {
                let index = subargs
                    .and_then(|args| args.value_of("index"))
                    .and_then(|index| index.parse::<usize>().ok())
                    .expect("Index was validated but isn't a number");

                match room.open_listed_thread(index) {
                    Some(handle) => {
                        if let Ok(thread_buffer) = handle.upgrade() {
                            thread_buffer.switch_to();
                        }
                    }
                    None => Weechat::print(&format!(
                        "{}{}: Thread {} is not in the last listing.",
                        Weechat::prefix(Prefix::Error),
                        PLUGIN_NAME,
                        index,
                    )),
                }
            }
            _ => (),
        }
    }

    fn run(&self, buffer: &Buffer, args: &ArgMatches) {
        match args.subcommand() {
            ("connect", Some(subargs)) => self.connect_command(subargs),
            ("disconnect", Some(subargs)) => self.disconnect_command(subargs),
            ("sso-complete", Some(subargs)) => {
                self.sso_complete_command(subargs)
            }
            ("join", Some(subargs)) => self.join_command(buffer, subargs),
            ("server", Some(subargs)) => self.server_command(subargs),
            ("devices", Some(subargs)) => {
                DevicesCommand::run(buffer, &self.servers, subargs)
            }
            ("keys", Some(subargs)) => {
                KeysCommand::run(buffer, &self.servers, subargs)
            }
            ("media", Some(subargs)) => {
                MediaCommand::run(buffer, &self.servers, subargs)
            }
            ("verify", Some(subargs)) => {
                VerifyCommand::run(buffer, &self.servers, subargs)
            }
            ("verification", Some(subargs)) => {
                VerificationCommand::run(buffer, &self.servers, subargs)
            }
            ("read", _) => {
                if let Some(room) = self.servers.find_room(buffer) {
                    room.mark_as_read();
                }
            }
            ("history", _) => {
                let Some(room) = self.servers.find_room(buffer) else {
                    Weechat::print(&format!(
                        "{}{}: /matrix history needs to be run in a Matrix room buffer.",
                        Weechat::prefix(Prefix::Error),
                        PLUGIN_NAME,
                    ));
                    return;
                };

                if !room.has_history_page() {
                    room.print_history_page_result(
                        HistoryPageResult::Unavailable,
                    );
                    return;
                }

                Weechat::spawn(async move {
                    let result = room.get_interactive_history_page().await;
                    room.print_history_page_result(result);
                })
                .detach();
            }
            ("thread", Some(subargs)) => self.thread_command(buffer, subargs),
            ("cursor", Some(subargs)) => self.cursor_command(buffer, subargs),
            ("threads", Some(subargs)) => {
                self.threads_command(buffer, subargs)
            }
            ("version", _) => {
                Weechat::print(&format!(
                    "{}: weechat-matrix version {} ({})",
                    PLUGIN_NAME,
                    env!("CARGO_PKG_VERSION"),
                    option_env!("GIT_DESCRIBE").unwrap_or("unknown"),
                ));
            }
            _ => unreachable!(),
        }
    }
}

impl CommandCallback for MatrixCommand {
    fn callback(
        &mut self,
        _weechat: &Weechat,
        buffer: &Buffer,
        arguments: Args,
    ) {
        let server_command = SubCommand::with_name("server")
            .about("List, add or delete Matrix servers.")
            .subcommand(
                SubCommand::with_name("add")
                    .about("Add a new Matrix server.")
                    .arg(
                        Arg::with_name("name")
                            .value_name("server-name")
                            .required(true),
                    )
                    .arg(
                        Arg::with_name("homeserver")
                            .required(true)
                            .validator(MatrixServer::parse_url),
                    ),
            )
            .subcommand(
                SubCommand::with_name("delete")
                    .about("Delete an existing Matrix server.")
                    .arg(
                        Arg::with_name("name")
                            .value_name("server-name")
                            .required(true),
                    ),
            )
            .subcommand(
                SubCommand::with_name("list")
                    .about("List the configured Matrix servers."),
            )
            .subcommand(
                SubCommand::with_name("listfull")
                    .about("List detailed information about the configured Matrix servers."),
            );

        let argparse = Argparse::new("matrix")
            .about("Matrix chat protocol command.")
            .global_settings(&[
                ArgParseSettings::DisableHelpFlags,
                ArgParseSettings::DisableVersion,
                ArgParseSettings::VersionlessSubcommands,
            ])
            .setting(ArgParseSettings::SubcommandRequiredElseHelp)
            .subcommand(server_command)
            .subcommand(
                SubCommand::with_name("devices")
                    .about(DevicesCommand::DESCRIPTION)
                    .settings(DevicesCommand::SETTINGS)
                    .subcommands(DevicesCommand::subcommands()),
            )
            .subcommand(
                SubCommand::with_name("keys")
                    .about(KeysCommand::DESCRIPTION)
                    .settings(KeysCommand::SETTINGS)
                    .subcommands(KeysCommand::subcommands()),
            )
            .subcommand(
                SubCommand::with_name("media")
                    .about(MediaCommand::DESCRIPTION)
                    .settings(MediaCommand::SETTINGS)
                    .subcommands(MediaCommand::subcommands()),
            )
            .subcommand(
                SubCommand::with_name("verification")
                    .about(VerificationCommand::DESCRIPTION)
                    .settings(VerificationCommand::SETTINGS)
                    .subcommands(VerificationCommand::subcommands()),
            )
            .subcommand(VerifyCommand::parser())
            .subcommand(
                SubCommand::with_name("connect")
                    .about("Connect to Matrix servers.")
                    .arg(
                        Arg::with_name("name")
                            .value_name("server-name")
                            .required(true)
                            .multiple(true),
                    ),
            )
            .subcommand(
                SubCommand::with_name("disconnect")
                    .about("Disconnect from one or all Matrix servers")
                    .arg(
                        Arg::with_name("name")
                            .value_name("server-name")
                            .required(true),
                    ),
            )
            .subcommand(
                SubCommand::with_name("sso-complete")
                    .about("Finish SSO login with a copied loginToken")
                    .arg(
                        Arg::with_name("name")
                            .value_name("server-name")
                            .required(true),
                    )
                    .arg(
                        Arg::with_name("login-token")
                            .value_name("login-token")
                            .required(true),
                    ),
            )
            .subcommand(
                SubCommand::with_name("join")
                    .about("Join a Matrix room by ID or alias")
                    .arg(
                        Arg::with_name("room")
                            .value_name("room-id-or-alias")
                            .required(true),
                    ),
            )
            .subcommand(
                SubCommand::with_name("read")
                    .about("Mark the current room as read."),
            )
            .subcommand(
                SubCommand::with_name("history").about(
                    "Load an older page of messages in the current room.",
                ),
            )
            .subcommand(
                SubCommand::with_name("thread")
                    .about("Open a thread buffer and load its history.")
                    .setting(ArgParseSettings::AllowLeadingHyphen)
                    .arg(
                        Arg::with_name("event")
                            .value_name("event-id|index|/pattern/")
                            .required(true)
                            .multiple(true),
                    ),
            )
            .subcommand(
                SubCommand::with_name("cursor")
                    .about("Act on the message under the cursor (for cursor-mode keys).")
                    .setting(ArgParseSettings::AllowLeadingHyphen)
                    .arg(
                        Arg::with_name("action")
                            .possible_values(&["reply", "thread", "id", "link"])
                            .required(true),
                    )
                    // Tags hold display names, which may contain spaces.
                    .arg(Arg::with_name("tags").required(true).multiple(true)),
            )
            .subcommand(
                SubCommand::with_name("threads")
                    .about("List the threads of the current room.")
                    .setting(ArgParseSettings::SubcommandRequiredElseHelp)
                    .subcommand(
                        SubCommand::with_name("list")
                            .about("List thread roots, newest activity first.")
                            .arg(
                                Arg::with_name("include")
                                    .possible_values(&["all", "participated"])
                                    .required(false),
                            ),
                    )
                    .subcommand(
                        SubCommand::with_name("more")
                            .about("Fetch the next page of the thread list."),
                    )
                    .subcommand(
                        SubCommand::with_name("open")
                            .about("Open a thread from the last listing.")
                            .arg(
                                Arg::with_name("index")
                                    .required(true)
                                    .validator(parse_thread_index),
                            ),
                    ),
            )
            .subcommand(
                SubCommand::with_name("version")
                    .about("Show version information about weechat-matrix."),
            );

        parse_and_run(argparse, arguments, |args| self.run(buffer, args));
    }
}
