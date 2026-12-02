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
  def sample_laravel_grant
    code_block "rust", <<~RUST
      // GET /posts/{post}/grant
      pub async fn grant(
          user: Authenticated<User>,
          post: Post,
          yrby: Inject<Yrby>,
      ) -> laravel::Result<Json<Value>> {
          user.authorize(PostPolicy::edit, &post).await?;
          let grant = yrby.grant_for(&post, "body", 3600).await?;
          Ok(Json(json!({ "grant": grant })))
      }
    RUST
  end

  def sample_laravel_channel
    code_block "rust", <<~RUST
      // src/routes/channels.rs
      pub fn channels(channel: &mut Channels) {
          channel.private("yrby.post.{post}.body", may_edit);
      }

      async fn may_edit(post: Post, user: Authenticated<User>) -> laravel::Result<bool> {
          user.can(PostPolicy::edit, &post).await
      }
    RUST
  end

  def sample_laravel_browser
    code_block "js", <<~JS
      import { openDocument } from "yrby-laravel";

      const user = { name: "Ada", color: "#2563eb" };
      const grantUrl = `/posts/${postId}/grant`;
      const { doc, provider } = await openDocument(grantUrl, { echo, user });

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

  def sample_laravel_read
    code_block "rust", <<~RUST
      // The post's body, as one Yjs update, or None if nobody has written yet.
      let state = yrby.state_for(&post, "body").await?;

      // When the post is deleted, delete its document too.
      yrby.forget(&post, "body").await?;
    RUST
  end

  def sample_laravel_relationship
    code_block "rust", <<~RUST
      // Every model in this app that has yrby documents.
      #[morph]
      pub enum Documented {
          Post(Post),
      }

      // A row of yrby's y_documents table, as a model of your own.
      #[model(table = "y_documents")]
      pub struct Document {
          pub id: i64,
          pub key: String,
          pub record_type: Option<MorphType<Documented>>,
          pub record_id: Option<i64>,
          pub name: Option<String>,
          pub created_at: Timestamp,
          pub updated_at: Timestamp,
          #[morph_to]
          pub record: MorphTo<Option<Documented>>,
      }

      // On Post:
      #[morph_many(Document::record)]
      pub documents: MorphMany<Document>,
    RUST
  end

  def sample_laravel_env
    code_block "bash", <<~ENV
      # .env
      YRBY_SECRET=a-long-random-string   # signs grants
      YRBY_ENCRYPT=true                  # encrypt documents with APP_KEY
    ENV
  end
end
