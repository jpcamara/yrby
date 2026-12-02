# The code samples on the Laravel page. They live in Ruby for the same reason
# the Lexxy page's do: a heredoc inside an ERB output tag picks up the
# template's compiled code. added_lines_code and code_block come from
# ApplicationHelper.
module LaravelPageHelper
  def sample_laravel_cargo
    added_lines_code(<<~TOML, add: ["yrby-laravel"])
      [dependencies]
      laravel-rust = { version = "0.1", features = ["database-postgres", "reverb"] }
      yrby-laravel = { git = "https://github.com/jpcamara/yrby-laravel" }
    TOML
  end

  def sample_laravel_provider
    added_lines_code(<<~RUST, add: ["YrbyServiceProvider"])
      Application::configure()
          .with_providers(|providers| {
              providers.add(YrbyServiceProvider);
          })
    RUST
  end

  def sample_laravel_install
    added_lines_code(<<~BASH, add: ["laravel migrate"])
      laravel migrate
    BASH
  end

  # The longer samples, with syntax highlighting.
  def sample_laravel_setup
    code_block "rust", <<~RUST
      // src/models.rs: a post has documents
      impl Collaborative for Post {}

      // src/routes.rs: the body's route and its channel
      pub fn web(route: &mut Router) {
          route.document("/posts/{post}/body", "body", PostPolicy::edit);
      }

      pub fn channels(channel: &mut Channels) {
          channel.document("body", PostPolicy::edit);
      }
    RUST
  end

  def sample_laravel_route
    code_block "rust", <<~RUST
      // POST /posts/{post}/body, written out
      pub async fn body(
          user: Authenticated<User>,
          post: Post,
          yrby: Inject<Yrby>,
          request: Request,
      ) -> laravel::Result<Json<Value>> {
          user.authorize(PostPolicy::edit, &post).await?;
          yrby.sync_for(&post, "body", &request).await
      }
    RUST
  end

  def sample_laravel_edit
    code_block "rust", <<~RUST
      use yrby_laravel::yrs::{Transact, XmlElementPrelim, XmlFragment, XmlTextPrelim};

      // Add a paragraph to a post's body, as Tiptap stores one.
      yrby.edit(&post, "body", |doc| {
          let body = doc.get_or_insert_xml_fragment("default");
          let text = XmlTextPrelim::new(note);
          let paragraph = XmlElementPrelim::new("paragraph", [text.into()]);
          body.push_back(&mut doc.transact_mut(), paragraph);
      })
      .await?;
    RUST
  end

  def sample_laravel_browser
    code_block "js", <<~JS
      import { openDocument } from "yrby-laravel";

      const user = { name: "Ada", color: "#2563eb" };
      const { doc, provider } = openDocument(`/posts/${postId}/body`, { echo, user });

      const editor = new Editor({
        element,
        extensions: [
          StarterKit.configure({ undoRedo: false }),
          Collaboration.configure({ document: doc }),
          CollaborationCaret.configure({ provider, user }),
        ],
      });
    JS
  end
end
