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
      // src/models/post.rs: a post has documents
      impl Collaborative for Post {}

      // src/routes/web.rs: who may edit a post's documents
      route.documents(PostPolicy::edit);
    RUST
  end

  def sample_laravel_tag
    code_block "html", <<~HTML
      <yrby-document src="/yrby/post/42/body"></yrby-document>
    HTML
  end

  def sample_laravel_element
    code_block "js", <<~JS
      import "yrby-laravel/element";

      // Once for the whole app, whatever the model.
      document.addEventListener("yrby:synced", ({ target, detail }) => {
        const editor = new Editor({
          element: target,
          extensions: [
            StarterKit.configure({ undoRedo: false }),
            Collaboration.configure({ document: detail.doc }),
            CollaborationCaret.configure({ provider: detail.provider, user: detail.user }),
          ],
        });
        detail.signal.addEventListener("abort", () => editor.destroy(), { once: true });
      });
    JS
  end

  def sample_laravel_route
    code_block "rust", <<~RUST
      // POST /posts/{post}/body, written out
      pub async fn body(
          user: Authenticated<User>,
          post: Post,
          request: Request,
      ) -> laravel::Result<Json<Value>> {
          user.authorize(PostPolicy::edit, &post).await?;
          post.document("body").sync(&request).await
      }
    RUST
  end

  def sample_laravel_edit
    code_block "rust", <<~RUST
      use yrby_laravel::yrs::{Transact, XmlElementPrelim, XmlFragment, XmlTextPrelim};

      // Add a paragraph to a post's body, as Tiptap stores one.
      post.document("body")
          .edit(|doc| {
              let body = doc.get_or_insert_xml_fragment("default");
              let text = XmlTextPrelim::new(note);
              let paragraph = XmlElementPrelim::new("paragraph", [text.into()]);
              body.push_back(&mut doc.transact_mut(), paragraph);
          })
          .await?;
    RUST
  end

  def sample_laravel_browser
    code_block "js", <<~TSX
      import { useDocument } from "yrby-laravel/react";

      export default function Post({ post, user }) {
        const { document, refused } = useDocument(`/yrby/post/${post.id}/body`, { user });

        // null until the document has caught up with the server
        return document && <Editor document={document} user={user} editable={!refused} />;
      }

      function Editor({ document, user, editable }) {
        const editor = useEditor({
          editable,
          extensions: [
            StarterKit.configure({ undoRedo: false }),
            Collaboration.configure({ document: document.doc }),
            CollaborationCaret.configure({ provider: document.provider, user }),
          ],
        }, [document]);
        return <EditorContent editor={editor} />;
      }
    TSX
  end
end
